//! The ear behind the voice ports. One `pond_ear::Ear` runs on its own thread with a permanent
//! microphone claim, fed the microphone and everything the pond plays, and serves the voice loop
//! as its wake detector, its voice input and its interrupt watch.

mod echo;
mod enrol;
mod hearing;
mod reference;
mod worker;

use echo::Spoken;

pub use enrol::{TakeEar, TakeHeard, ENROL_MAX_SECONDS};
pub use hearing::Hearing;
/// What the operating system says this process holds.
pub use pond_ear::ear::mem::{
    now as process_memory, release as release_process_memory, Mem as ProcessMemory,
};
pub use pond_ear::score::{Policy, Print};
pub use pond_ear::{Household, ModelFile};

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use pond_audio::MicHandle;
use pond_core::models::ports::interrupt::{Interrupt, InterruptWatch};
use pond_core::models::ports::voice_input::{HeardAudio, VoiceInput, UNWORDED_SPEECH};
use pond_core::models::ports::wake_word::{StreamingWakeWordDetector, WakeWordActivation};
use pond_core::shared::domain::agent::{ThrottledAudioLevelSink, WorkflowState};
use pond_core::shared::services::chat::{SpokenObserver, StateObserver};
use pond_ear::ear::endpoint::{SEGMENT_MIN_SPEECH_MS, WAKE_PHRASE_MS};
use pond_ear::ear::WakeConfig;
use pond_ear::Ear;
use tokio::sync::oneshot;

use worker::{Cmd, Heard, ListenFrom, RefChunk, Segment, Woke, Worker, WorkerState};

/// What a [`Transcriber`] made of some audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transcript {
    /// What was read, empty when the audio holds no words.
    Words(String),
    /// Nobody read the audio, so it says nothing about what was said.
    NotTranscribed,
}

/// Speech-to-text for what the ear endpoints.
pub trait Transcriber: Send + Sync {
    /// 16 kHz mono f32 to text, Whisper's artifacts stripped and the wake phrase left in; blocking.
    fn transcribe(&self, pcm: &[f32]) -> Result<Transcript>;

    /// A segment's opening, read for the wake phrase: most segments are a room's other talk, so
    /// this may be cheaper than `transcribe`.
    fn scan(&self, pcm: &[f32]) -> Result<Transcript> {
        self.transcribe(pcm)
    }

    /// Whether the chat model hears recordings itself, so one nobody worded is still worth
    /// sending; blocking. Asked every time: the model can change while the ear runs.
    fn model_hears(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeMode {
    /// The ear's "hey goose" CNN.
    HeyGoose,
    /// Whisper on each speech segment the ear endpoints, for any phrase.
    Segments,
}

/// What the ear calls Voice Match's model in its parts table.
pub const VOICE_MATCH_LABEL: &str = "ResNet34-LM";

/// One part of the ear and the bytes it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EarPart {
    pub role: &'static str,
    pub name: String,
    pub bytes: usize,
}

/// Played when the wake word is heard.
pub type Cue = Arc<dyn Fn() + Send + Sync>;

/// Told, again and again while somebody is being listened to, for how long that may last.
pub type Attending = Arc<dyn Fn(Duration) + Send + Sync>;

/// Mono f32 at a sample rate, as `pond_audio_out::PlaybackTap` delivers it.
pub type Tap = Arc<dyn Fn(&[f32], u32) + Send + Sync>;

/// A longer segment is matched on its opening only: the wake phrase starts a request, and a
/// television talking for half a minute is not worth transcribing whole.
pub const WAKE_SCAN_SECONDS: usize = 6;

pub struct EarConfig {
    pub wake: WakeMode,
    /// Normalized forms of the wake phrase (`pond_voice::text::wake_triggers`): matched in
    /// segments and stripped from the front of every transcript.
    pub triggers: Vec<String>,
    /// Shown while the loop waits for the wake word.
    pub prompt: String,
    /// The least time from the mixer pulling a sample to the microphone hearing it. The
    /// canceller's delay search covers the rest, but only after the stamp, never before.
    pub output_latency_ms: u32,
    pub cue: Option<Cue>,
    pub attending: Option<Attending>,
    pub audio_level: Option<Arc<ThrottledAudioLevelSink>>,
    /// Voice Match's speaker model (`.vmw`); without it nobody is recognised.
    pub speaker: Option<ModelFile>,
}

impl EarConfig {
    pub fn new(wake: WakeMode, triggers: Vec<String>, prompt: impl Into<String>) -> EarConfig {
        EarConfig {
            wake,
            triggers,
            prompt: prompt.into(),
            output_latency_ms: 10,
            cue: None,
            attending: None,
            audio_level: None,
            speaker: None,
        }
    }
}

/// Voice Match's ResNet34 as the ear loads it: the `.vmw` beside the ONNX, converted once.
pub fn load_speaker(onnx: &Path) -> Result<ModelFile> {
    let vmw = onnx.with_extension("vmw");
    let path = match vmw.exists() {
        true => vmw,
        false => pond_ear::convert::ensure_vmw(onnx)
            .with_context(|| format!("converting {}", onnx.display()))?,
    };
    ModelFile::read(&path).with_context(|| format!("loading {}", path.display()))
}

/// Silero as the ear loads it: converted once to `.vmw` beside the ONNX, since parsing ONNX in a
/// long-lived process grows it by three times the model.
pub fn load_vad(silero_onnx: &Path) -> Result<ModelFile> {
    let vmw = pond_ear::convert::ensure_vmw(silero_onnx)
        .with_context(|| format!("converting {}", silero_onnx.display()))?;
    ModelFile::read(&vmw).with_context(|| format!("loading {}", vmw.display()))
}

enum Primed {
    Woke(Woke),
    Audio(Vec<f32>),
    Onset(Instant),
}

pub struct EarRig {
    cmds: Sender<Cmd>,
    refs: Sender<RefChunk>,
    engaged: Arc<worker::Engaged>,
    triggers: Vec<String>,
    prompt: String,
    transcriber: Arc<dyn Transcriber>,
    last_wake: Mutex<Option<Woke>>,
    primed: Mutex<Option<Primed>>,
    parts: Mutex<Vec<EarPart>>,
    /// Who Voice Match heard wake the pond; a follow-up must be their voice too.
    waker: Mutex<Option<String>>,
    spoken: Arc<Mutex<Spoken>>,
    /// The recording behind what `listen` last returned, for a model that hears, and how many
    /// samples of it are speech.
    heard_audio: Mutex<Option<(Vec<f32>, usize)>>,
    /// What `listen` last heard went on in the waker's conversation in a voice Voice Match did not
    /// recognise.
    unrecognised_follow_up: AtomicBool,
}

impl EarRig {
    /// Start the ear on `mic` with Silero `vad`; call inside the runtime. It claims the mic until
    /// the rig is dropped, so the ear's clock never has a gap.
    pub fn start(
        mut cfg: EarConfig,
        vad: ModelFile,
        mic: MicHandle,
        transcriber: Arc<dyn Transcriber>,
    ) -> Result<Arc<EarRig>> {
        let wake = WakeConfig::hey_goose().context("loading the wake model")?;
        let mut ear_cfg = pond_ear::Config::new(wake, vad);
        ear_cfg.segments = cfg.wake == WakeMode::Segments;
        ear_cfg.speaker = cfg
            .speaker
            .take()
            .map(|model| pond_ear::ear::SpeakerConfig {
                model,
                label: VOICE_MATCH_LABEL.into(),
                max_seconds: pond_ear::ear::machine::SPEAKER_MAX_SECONDS,
            });
        let ear = Ear::new(ear_cfg, Household::default()).context("starting the ear")?;
        let parts = ear
            .parts()
            .into_iter()
            .map(|p| EarPart {
                role: p.role,
                name: p.name,
                bytes: p.bytes.total(),
            })
            .collect();
        let rig = EarRig::with_hearing(cfg, Box::new(ear), mic, transcriber)?;
        *rig.parts.lock().unwrap_or_else(|e| e.into_inner()) = parts;
        Ok(rig)
    }

    /// How long nobody has been speaking, nor a request been endpointed, matched or answered. A
    /// request is under way from its first word, long before the loop hears of the wake that opened
    /// it, and whoever was answered may well go on.
    pub fn quiet_for(&self) -> std::time::Duration {
        self.engaged.quiet_for()
    }

    /// What each part of the ear holds, as it started.
    pub fn parts(&self) -> Vec<EarPart> {
        self.parts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn with_hearing(
        cfg: EarConfig,
        hearing: Box<dyn Hearing>,
        mic: MicHandle,
        transcriber: Arc<dyn Transcriber>,
    ) -> Result<Arc<EarRig>> {
        let (cmds, cmd_rx) = std::sync::mpsc::channel();
        let (refs, ref_rx) = std::sync::mpsc::channel();
        let engaged = Arc::new(worker::Engaged::new());
        let segments = match cfg.wake {
            WakeMode::Segments => {
                let runtime = tokio::runtime::Handle::try_current()
                    .map_err(|_| anyhow!("the ear's Whisper wake needs a Tokio runtime"))?;
                let (tx, rx) = tokio::sync::mpsc::channel::<Segment>(1);
                runtime.spawn(worker::match_segments(
                    rx,
                    cmds.clone(),
                    engaged.clone(),
                    transcriber.clone(),
                    cfg.triggers.clone(),
                ));
                Some(tx)
            }
            WakeMode::HeyGoose => None,
        };
        let spoken = Arc::new(Mutex::new(Spoken::default()));
        let worker = Worker {
            hearing,
            mic,
            cmds: cmd_rx,
            refs: ref_rx,
            segments,
            latency: (cfg.output_latency_ms as usize) * reference::RATE as usize / 1000,
            cue: cfg.cue,
            attending: cfg.attending,
            audio_level: cfg.audio_level,
            engaged: engaged.clone(),
            state: WorkerState::new(spoken.clone()),
        };
        std::thread::Builder::new()
            .name("pond-ear".into())
            .spawn(move || worker.run())
            .context("spawning the ear thread")?;
        Ok(Arc::new(EarRig {
            cmds,
            refs,
            engaged,
            triggers: cfg.triggers,
            prompt: cfg.prompt,
            transcriber,
            last_wake: Mutex::new(None),
            primed: Mutex::new(None),
            parts: Mutex::new(Vec::new()),
            waker: Mutex::new(None),
            spoken,
            heard_audio: Mutex::new(None),
            unrecognised_follow_up: AtomicBool::new(false),
        }))
    }

    /// For `pond_audio_out::set_playback_tap`: what the speaker plays, for the echo canceller.
    /// It only stamps and queues, as the audio thread needs.
    pub fn tap(&self) -> Tap {
        let refs = self.refs.clone();
        Arc::new(move |pcm: &[f32], rate: u32| {
            let _ = refs.send(RefChunk {
                at: Instant::now(),
                rate,
                pcm: pcm.to_vec(),
            });
        })
    }

    /// For `ChatService::with_state_observer`: moves the ear through Think and Speak with the
    /// loop, and back to Wait.
    pub fn state_hook(&self) -> StateObserver {
        let cmds = self.cmds.clone();
        Arc::new(move |state: WorkflowState| {
            let _ = cmds.send(Cmd::Loop(state));
        })
    }

    /// For `ChatService::with_spoken_observer` and `pond_audio_out::set_spoken_tap`: what the
    /// pond says, so its echo is not taken for a wake.
    pub fn spoken_hook(&self) -> SpokenObserver {
        let cmds = self.cmds.clone();
        let spoken = self.spoken.clone();
        Arc::new(move |text: &str| {
            let _ = cmds.send(Cmd::Spoken(text.to_string()));
            let now = Instant::now();
            let mut s = spoken.lock().unwrap();
            s.forget_old(now, None);
            s.say(text, now);
        })
    }

    /// Who Voice Match may recognise.
    pub fn set_household(&self, household: Household) {
        let _ = self.cmds.send(Cmd::Household(household));
    }

    /// Hear no wake word and start no request until `until`; `None` resumes now.
    pub fn pause_until(&self, until: Option<Instant>) {
        let _ = self.cmds.send(Cmd::Pause(until));
    }

    /// Start recognising voices without a restart: the network is built and warmed here, on the
    /// caller's thread, so the ear thread only swaps it in. Blocking.
    pub fn load_speaker(&self, model: ModelFile) -> Result<()> {
        let mut net = pond_ear::ear::parts::SpeakerNet::new(
            model,
            VOICE_MATCH_LABEL,
            pond_ear::ear::machine::SPEAKER_MAX_SECONDS,
        )
        .context("loading the speaker model")?;
        net.warm_up(pond_ear::Rung::fastest());
        self.cmds
            .send(Cmd::Speaker(Box::new(net)))
            .map_err(|_| anyhow!("the ear has stopped"))
    }

    fn command(&self, raw: &str) -> String {
        let command = pond_voice::text::strip_leading_wake_word(raw, &self.triggers);
        match pond_voice::text::only_wake_words(&command, &self.triggers) {
            true => String::new(),
            false => command,
        }
    }

    /// Whether a recording with no words goes to the model, which needs `least` of its samples to
    /// be speech: its length says nothing, since it can hold seconds of quiet around a click.
    async fn forwards_unworded(&self, voiced: usize, least: usize) -> bool {
        if voiced < least {
            return false;
        }
        let transcriber = self.transcriber.clone();
        tokio::task::spawn_blocking(move || transcriber.model_hears())
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "ear: could not ask whether the model hears");
                false
            })
    }

    /// Ends a listen nothing more came to. A request too short to send while more could follow
    /// goes now, if there was any speech past the wake phrase.
    async fn give_up(&self, path: &'static str, begun: Option<Begun>) -> Result<Option<String>> {
        let begun = begun.unwrap_or_default();
        if self
            .forwards_unworded(begun.voiced, MIN_SHORT_REQUEST)
            .await
        {
            log_path("short_request", begun.voiced);
            return self.kept(UNWORDED_SPEECH.to_string(), begun.pcm, begun.voiced);
        }
        log_path(path, begun.voiced);
        Ok(Some(String::new()))
    }

    /// `command`, with `pcm` kept as the recording it came from.
    fn kept(&self, command: String, pcm: Vec<f32>, voiced: usize) -> Result<Option<String>> {
        *self.heard_audio.lock().unwrap_or_else(|e| e.into_inner()) = Some((pcm, voiced));
        Ok(Some(command))
    }

    /// The words already read from `pcm`, else what the transcriber makes of it now.
    async fn read(&self, transcript: Option<String>, pcm: &[f32]) -> Result<Transcript> {
        match transcript {
            Some(words) => Ok(Transcript::Words(words)),
            None => self.transcribe(pcm.to_vec()).await,
        }
    }

    async fn transcribe(&self, pcm: Vec<f32>) -> Result<Transcript> {
        let transcriber = self.transcriber.clone();
        let mut reading = tokio::task::spawn_blocking(move || transcriber.transcribe(&pcm));
        loop {
            match tokio::time::timeout(STILL_READING_EVERY, &mut reading).await {
                Ok(read) => return read.context("transcription panicked")?,
                Err(_) => {
                    let _ = self.cmds.send(Cmd::Reading);
                }
            }
        }
    }

    async fn heard(&self, from: ListenFrom) -> Result<Heard> {
        let (reply, heard) = oneshot::channel();
        self.cmds
            .send(Cmd::Listen { from, reply })
            .map_err(|_| anyhow!("the ear has stopped"))?;
        heard.await.map_err(|_| anyhow!("the ear has stopped"))
    }
}

impl Drop for EarRig {
    fn drop(&mut self) {
        let _ = self.cmds.send(Cmd::Shutdown);
    }
}

/// How often the worker is told a request is still being read, well within what one word of it
/// holds (`QUIET_UNTIL_THE_TURN`).
const STILL_READING_EVERY: Duration = Duration::from_secs(1);
/// The wake phrase alone this many times over ends a listen: a second is the person repeating it.
const WAKE_ALONE_ROUNDS: usize = 2;
/// How long noise may keep a listen going: the reply's tail, still in the ring when the follow-up
/// starts, arrives as several blips at once, and none of them is the person.
const NOISE_PATIENCE: Duration = Duration::from_secs(8);
/// Less speech than this, with no words read in it, is taken for noise even when the model hears.
/// Voiced time: a spoken "yes" holds about 300 ms.
const MIN_UNWORDED_VOICED: usize = reference::RATE as usize * SEGMENT_MIN_SPEECH_MS / 1000;
/// What is left of a wake's speech once the phrase is taken off must reach this before it is a
/// request the scan could not read: a phrase said slowly, or twice, runs over too.
const MIN_UNREAD_REQUEST: usize = reference::RATE as usize / 2;
/// The least speech after a wake that is sent when nothing follows it: a click is under 100 ms, a
/// short word ("stop") about 200.
const MIN_SHORT_REQUEST: usize = reference::RATE as usize / 10;
const WAKE_PHRASE_VOICED: usize = reference::RATE as usize * WAKE_PHRASE_MS / 1000;

/// A request a wake opened that nobody has read and that holds too little speech to send yet.
#[derive(Default)]
struct Begun {
    /// Where it began in the ear's own ring, which the next recording reaches back to.
    start: Option<usize>,
    /// What came before it from outside that ring.
    capture: Vec<f32>,
    /// All of it so far.
    pcm: Vec<f32>,
    voiced: usize,
}

/// One line for each way a listen settles what was said.
fn log_path(path: &'static str, voiced: usize) {
    tracing::info!(
        target: "giap::trace",
        kind = "room_request_path",
        path,
        voiced_ms = voiced * 1000 / reference::RATE as usize,
        "what the ear did with what it heard"
    );
}

/// Where a recording's loudest sample is brought before the model hears it.
const HEARD_PEAK: f32 = 0.7;
/// At most 30 dB: more raises the room's noise floor as much as the voice.
const MAX_HEARD_GAIN: f32 = 31.6;

/// `pcm` brought up to [`HEARD_PEAK`], with its peak before and the gain given. The room's
/// microphone can sit near -50 dBFS, and Whisper's path raises quiet audio while the model's did
/// not, so the model heard near-silence where Whisper heard words.
fn raised_for_the_model(mut pcm: Vec<f32>) -> (Vec<f32>, f32, f32) {
    let peak = pcm.iter().fold(0f32, |m, v| m.max(v.abs()));
    if peak < 1e-4 {
        return (pcm, peak, 1.0);
    }
    let gain = (HEARD_PEAK / peak).clamp(1.0, MAX_HEARD_GAIN);
    pcm.iter_mut()
        .for_each(|v| *v = (*v * gain).clamp(-1.0, 1.0));
    (pcm, peak, gain)
}

/// The wake in `segment`, if its opening holds a trigger; the whole is transcribed only then.
pub(crate) fn wake_in(
    transcriber: &dyn Transcriber,
    triggers: &[String],
    segment: Segment,
) -> Result<Option<Woke>> {
    let scan = segment
        .pcm
        .len()
        .min(WAKE_SCAN_SECONDS * reference::RATE as usize);
    let Transcript::Words(opening) = transcriber.scan(&segment.pcm[..scan])? else {
        tracing::debug!("ear: a segment nobody read cannot wake the pond");
        return Ok(None);
    };
    if !pond_voice::text::heard_wake(&opening, triggers) {
        tracing::debug!(heard = %opening, "ear: segment without the wake phrase");
        return Ok(None);
    }
    // The opening's words are not the whole request, so they never stand in for it.
    let transcript = match scan < segment.pcm.len() {
        true => match transcriber.transcribe(&segment.pcm)? {
            Transcript::Words(words) => Some(words),
            Transcript::NotTranscribed => None,
        },
        false => Some(opening.clone()),
    };
    tracing::info!(
        heard = %transcript.as_deref().unwrap_or(&opening),
        whole = transcript.is_some(),
        "ear: wake phrase in a segment"
    );
    Ok(Some(Woke {
        start: segment.start,
        end: segment.end,
        pcm: segment.pcm,
        voiced: segment.voiced.saturating_sub(WAKE_PHRASE_VOICED),
        speaker: None,
        transcript,
        opening: Some(opening),
        cut: segment.cut,
    }))
}

#[async_trait]
impl StreamingWakeWordDetector for EarRig {
    async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
        let (reply, woke) = oneshot::channel();
        self.cmds
            .send(Cmd::Wake { reply })
            .map_err(|_| anyhow!("the ear has stopped"))?;
        let woke = woke
            .await
            .map_err(|_| anyhow!("the ear has stopped"))?
            .map_err(|e| anyhow!(e))?;
        let wav = pond_voice::dsp::encode_wav_pcm16(
            &pond_voice::dsp::f32_to_pcm16(&woke.pcm),
            reference::RATE,
        );
        let speaker = woke.speaker.clone();
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) =
            speaker.as_ref().map(|s| s.profile_id.clone());
        *self.last_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(woke);
        Ok(WakeWordActivation {
            captured_audio: Some(wav),
            speaker,
            endpointed: true,
        })
    }

    fn activation_prompt(&self) -> &str {
        &self.prompt
    }

    /// The interrupt watch covers turns; racing this too would take the same wake twice.
    fn supports_interruption(&self) -> bool {
        false
    }
}

#[async_trait]
impl VoiceInput for EarRig {
    async fn listen(&self) -> Result<Option<String>> {
        *self.heard_audio.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.unrecognised_follow_up.store(false, Ordering::SeqCst);
        let primed = self.primed.lock().unwrap_or_else(|e| e.into_inner()).take();
        // Its wake said whose it is. A voice over a reply is primed too, but the loop keeps the
        // waker it had, so that is judged as a follow-up is, unless the waker's own wake is in it.
        let mut own_wake = matches!(&primed, Some(Primed::Woke(_) | Primed::Audio(_)));
        // A follow-up with no wake of its own: an identified waker's must be in their voice.
        let follow_up = primed.is_none();
        let mut from = ListenFrom::Now;
        let mut begun: Option<Begun> = None;
        match primed {
            // The ear is already endpointing the whole request from the wake's start.
            Some(Primed::Woke(woke)) if woke.cut => {
                from = ListenFrom::At {
                    sample: woke.start,
                    asked: true,
                }
            }
            Some(Primed::Woke(woke)) => match self.read(woke.transcript, &woke.pcm).await? {
                Transcript::Words(raw) => {
                    let command = self.command(&raw);
                    if !command.is_empty() {
                        log_path("wake_words", woke.voiced);
                        return self.kept(command, woke.pcm, woke.voiced);
                    }
                    if self
                        .forwards_unworded(woke.voiced, MIN_UNREAD_REQUEST)
                        .await
                    {
                        log_path("wake_recording", woke.voiced);
                        return self.kept(UNWORDED_SPEECH.to_string(), woke.pcm, woke.voiced);
                    }
                    // The wake phrase alone: the request comes after it.
                    log_path("wake_phrase_alone", woke.voiced);
                    from = ListenFrom::At {
                        sample: woke.end,
                        asked: true,
                    };
                }
                Transcript::NotTranscribed => {
                    if self
                        .forwards_unworded(woke.voiced, MIN_UNWORDED_VOICED)
                        .await
                    {
                        log_path("wake_recording", woke.voiced);
                        return self.kept(UNWORDED_SPEECH.to_string(), woke.pcm, woke.voiced);
                    }
                    log_path("wake_then_listening_on", woke.voiced);
                    from = ListenFrom::GoingOn {
                        start: woke.start,
                        after: woke.end,
                    };
                    begun = Some(Begun {
                        start: Some(woke.start),
                        capture: Vec::new(),
                        pcm: woke.pcm,
                        voiced: woke.voiced,
                    });
                }
            },
            Some(Primed::Audio(pcm)) => {
                let speech = pond_ear::dsp::quality(&pcm).speech_s * reference::RATE as f32;
                let voiced = (speech as usize).saturating_sub(WAKE_PHRASE_VOICED);
                match self.read(None, &pcm).await? {
                    Transcript::Words(raw) => {
                        let command = self.command(&raw);
                        if !command.is_empty() {
                            log_path("capture_words", voiced);
                            return self.kept(command, pcm, voiced);
                        }
                        log_path("wake_phrase_alone", voiced);
                    }
                    Transcript::NotTranscribed => {
                        if self.forwards_unworded(voiced, MIN_UNWORDED_VOICED).await {
                            log_path("capture_recording", voiced);
                            return self.kept(UNWORDED_SPEECH.to_string(), pcm, voiced);
                        }
                        log_path("capture_then_listening_on", voiced);
                        begun = Some(Begun {
                            start: None,
                            capture: pcm.clone(),
                            pcm,
                            voiced,
                        });
                    }
                }
            }
            Some(Primed::Onset(onset)) => from = ListenFrom::Since(onset),
            None => {}
        }
        let listening_since = Instant::now();
        let mut wake_alone = 0;
        loop {
            let (start, end, pcm, voiced, transcript, speaker, woken_by) =
                match self.heard(from).await? {
                    Heard::Utterance {
                        start,
                        end,
                        pcm,
                        voiced,
                        transcript,
                        speaker,
                        woken_by,
                    } => (start, end, pcm, voiced, transcript, speaker, woken_by),
                    Heard::Silence => return self.give_up("nothing_said", begun).await,
                    Heard::Ended => {
                        log_path("listen_ended", 0);
                        return Ok(Some(String::new()));
                    }
                };
            let waker = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
            // Kept for the rest of this listen: after the wake phrase alone, the request comes next.
            own_wake |= woken_by.is_some() && woken_by == waker;
            // Set by each recording, as the last one is the request: a noise before it is dropped,
            // and a request that goes on is heard again from its start.
            self.unrecognised_follow_up.store(
                !own_wake && waker.is_some() && speaker.is_none(),
                Ordering::SeqCst,
            );
            // Only another enrolled member's voice ends it: a short follow-up is often too little
            // for Voice Match to recognise even the waker.
            if follow_up {
                match (&waker, &speaker) {
                    (Some(waker), Some(who)) if who != waker => {
                        tracing::info!(
                            who = %who,
                            waker = %waker,
                            "ear: a follow-up in another member's voice ignored"
                        );
                        return Ok(Some(String::new()));
                    }
                    (Some(waker), None) => tracing::debug!(
                        waker = %waker,
                        "ear: a follow-up Voice Match did not recognise continues the conversation"
                    ),
                    _ => {}
                }
            }
            let (pcm, voiced) = match &begun {
                Some(begun) => ([&begun.capture[..], &pcm].concat(), begun.voiced + voiced),
                None => (pcm, voiced),
            };
            let raw = match self.read(transcript, &pcm).await? {
                Transcript::Words(raw) => raw,
                Transcript::NotTranscribed => {
                    if self.forwards_unworded(voiced, MIN_UNWORDED_VOICED).await {
                        log_path("recording", voiced);
                        return self.kept(UNWORDED_SPEECH.to_string(), pcm, voiced);
                    }
                    let waited_enough = listening_since.elapsed() >= NOISE_PATIENCE;
                    if follow_up {
                        // Nothing of a noise is kept: only a wake promises a request.
                        if waited_enough {
                            return self.give_up("only_noise", None).await;
                        }
                        log_path("too_little_speech", voiced);
                        from = ListenFrom::At {
                            sample: end,
                            asked: false,
                        };
                        continue;
                    }
                    let mut so_far = begun.take().unwrap_or_default();
                    let start = *so_far.start.get_or_insert(start);
                    so_far.pcm = pcm;
                    so_far.voiced = voiced;
                    if waited_enough {
                        return self.give_up("only_noise", Some(so_far)).await;
                    }
                    log_path("too_little_speech", voiced);
                    begun = Some(so_far);
                    from = ListenFrom::GoingOn { start, after: end };
                    continue;
                }
            };
            let cleaned = pond_voice::text::strip_whisper_artifacts(&raw);
            let command = self.command(&cleaned);
            let wake = pond_voice::text::heard_wake(&raw, &self.triggers);
            let least = match wake {
                true => MIN_UNREAD_REQUEST,
                false => MIN_UNWORDED_VOICED,
            };
            if command.is_empty() && self.forwards_unworded(voiced, least).await {
                log_path("recording", voiced);
                tracing::info!(
                    raw = %raw,
                    "ear: speech the transcriber could not word goes to the model as a recording"
                );
                return self.kept(UNWORDED_SPEECH.to_string(), pcm, voiced);
            }
            if command.is_empty() {
                if follow_up && wake {
                    return Ok(Some(String::new()));
                }
                if wake {
                    wake_alone += 1;
                    if wake_alone >= WAKE_ALONE_ROUNDS {
                        return Ok(Some(String::new()));
                    }
                } else {
                    // A blip lands as the reply ends or the cue plays; the words come after it.
                    if listening_since.elapsed() >= NOISE_PATIENCE {
                        return Ok(Some(String::new()));
                    }
                    tracing::info!(
                        raw = %raw,
                        "ear: only noise or filler hallucination heard, ignored; still listening"
                    );
                }
                from = ListenFrom::At {
                    sample: end,
                    asked: !follow_up,
                };
                continue;
            }
            let is_echo = self.spoken.lock().unwrap().echo_of(&cleaned).is_some()
                || self.spoken.lock().unwrap().echo_of(&command).is_some();
            if is_echo {
                tracing::info!(
                    raw = %raw,
                    command = %command,
                    "ear: transcript is an echo of the pond's own speech, ignored"
                );
                return Ok(Some(String::new()));
            }
            log_path("words", voiced);
            return self.kept(command, pcm, voiced);
        }
    }

    fn prompt(&self) -> &str {
        "listening"
    }

    fn prime_with_captured(&self, wav: Vec<u8>) {
        let primed = match self
            .last_wake
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            Some(woke) => Primed::Woke(woke),
            None => match pond_voice::dsp::decode_wav(&wav) {
                Ok(decoded) => Primed::Audio(pond_voice::dsp::resample_to_16k(
                    &decoded.samples,
                    decoded.sample_rate,
                )),
                Err(e) => {
                    tracing::warn!(error = %e, "ear: a primed capture that is not a WAV");
                    return;
                }
            },
        };
        *self.primed.lock().unwrap_or_else(|e| e.into_inner()) = Some(primed);
    }

    fn prime_with_onset(&self, onset: Instant) {
        *self.primed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Primed::Onset(onset));
    }

    fn take_heard_audio(&self) -> Option<HeardAudio> {
        let (pcm, voiced) = self
            .heard_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        let (raised, peak, gain) = raised_for_the_model(pcm);
        tracing::info!(
            target: "giap::trace",
            kind = "heard_audio_level",
            peak_dbfs = 20.0 * peak.max(1e-6).log10(),
            gain_db = 20.0 * gain.log10(),
            "the recording's level as the room heard it, and the gain it was given"
        );
        Some(HeardAudio {
            wav: pond_ear::wav::encode_wav16(&raised, reference::RATE),
            voiced_ms: Some((voiced * 1000 / reference::RATE as usize) as u32),
        })
    }

    fn take_unrecognised_follow_up(&self) -> bool {
        self.unrecognised_follow_up.swap(false, Ordering::SeqCst)
    }
}

#[async_trait]
impl InterruptWatch for EarRig {
    async fn wait_for_interrupt(&self) -> Interrupt {
        let (reply, interrupt) = oneshot::channel();
        if self.cmds.send(Cmd::Interrupt { reply }).is_err() {
            return std::future::pending().await;
        }
        match interrupt.await {
            Ok(interrupt) => interrupt,
            Err(_) => std::future::pending().await,
        }
    }
}

#[cfg(test)]
mod tests;
