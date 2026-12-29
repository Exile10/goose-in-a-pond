//! The ear thread's rules on a scripted ear and a scripted microphone running 20 times real time.

use super::*;
use pond_audio::testing::ScriptedCapture;
use pond_core::models::ports::interrupt::InterruptReason;
use pond_ear::{Event, State};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Default)]
struct Log {
    states: Vec<State>,
    listens: Vec<usize>,
    /// `(from, voiced)` of each listen that goes on with a request already begun.
    goes_on: Vec<(usize, usize)>,
    played: Vec<(usize, usize)>,
}

/// Emits what the test injects at its next push, and moves states as the real ear does.
struct FakeEar {
    log: Arc<Mutex<Log>>,
    inbox: Arc<Mutex<VecDeque<Event>>>,
    pushed: Arc<AtomicUsize>,
    speaking: Arc<AtomicBool>,
    audio: Vec<f32>,
    state: State,
    household: Household,
    /// Whose voice every span is.
    voice: Arc<Mutex<Option<String>>>,
}

impl Hearing for FakeEar {
    fn identify(&mut self, _start: usize, _end: usize) -> Option<String> {
        self.voice.lock().unwrap().clone()
    }

    fn set_speaker(&mut self, _speaker: pond_ear::ear::parts::SpeakerNet) {}

    fn push_into(&mut self, mic: &[f32], out: &mut Vec<Event>) {
        self.audio.extend_from_slice(mic);
        self.pushed.fetch_add(mic.len(), Ordering::SeqCst);
        let injected: Vec<Event> = self.inbox.lock().unwrap().drain(..).collect();
        for e in injected {
            match e {
                Event::Wake { .. } => self.state = State::Listen,
                Event::Utterance { .. } | Event::Silence { .. } => self.state = State::Wait,
                _ => {}
            }
            out.push(e);
        }
    }

    fn play(&mut self, at: usize, pcm: &[f32]) {
        self.log.lock().unwrap().played.push((at, pcm.len()));
    }

    fn set_state(&mut self, to: State) -> Option<Event> {
        self.log.lock().unwrap().states.push(to);
        self.state = to;
        None
    }

    fn listen(&mut self, start: usize) -> Option<Event> {
        self.log.lock().unwrap().listens.push(start);
        self.state = State::Listen;
        None
    }

    fn listen_on(&mut self, start: usize, from: usize, voiced: usize) -> Option<Event> {
        self.log.lock().unwrap().goes_on.push((from, voiced));
        self.listen(start)
    }

    fn audio(&self, start: usize, end: usize, out: &mut Vec<f32>) {
        out.clear();
        let end = end.min(self.audio.len());
        out.extend_from_slice(&self.audio[start.min(end)..end]);
    }

    fn state(&self) -> State {
        self.state
    }

    fn speaking(&self) -> bool {
        self.speaking.load(Ordering::SeqCst)
    }

    fn mic_samples(&self) -> usize {
        self.audio.len()
    }

    fn samples(&self) -> usize {
        self.audio.len()
    }

    fn set_household(&mut self, household: Household) {
        self.household = household;
    }

    fn household(&self) -> &Household {
        &self.household
    }
}

struct Ctl {
    log: Arc<Mutex<Log>>,
    inbox: Arc<Mutex<VecDeque<Event>>>,
    pushed: Arc<AtomicUsize>,
    speaking: Arc<AtomicBool>,
    mic: MicHandle,
    voice: Arc<Mutex<Option<String>>>,
    /// How often the ear said somebody is being listened to.
    attended: Arc<AtomicUsize>,
    /// The longest it said that for, in milliseconds.
    attended_for: Arc<AtomicUsize>,
    /// How often it said it for a request still to be read.
    held_for_a_turn: Arc<AtomicUsize>,
}

impl Ctl {
    fn at(&self) -> usize {
        self.pushed.load(Ordering::SeqCst)
    }

    fn emit(&self, e: Event) {
        self.inbox.lock().unwrap().push_back(e);
    }

    async fn until(&self, what: &str, cond: impl Fn(&Log, usize) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond(&self.log.lock().unwrap(), self.at()) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn listens(&self) -> Vec<usize> {
        self.log.lock().unwrap().listens.clone()
    }
}

impl Drop for Ctl {
    fn drop(&mut self) {
        self.mic.shutdown();
    }
}

/// Says each scripted line in turn, then nothing; remembers how much audio it was given.
#[derive(Default)]
struct Says {
    lines: Mutex<VecDeque<String>>,
    /// The chat model hears, so only segment openings are read.
    hears: AtomicBool,
    /// Reads everything even so.
    reads_all: bool,
    takes: Duration,
    /// The scan takes that long too.
    scans_slowly: bool,
    heard: Mutex<Vec<usize>>,
}

impl Says {
    fn new(lines: &[&str]) -> Arc<Says> {
        Arc::new(Says {
            lines: Mutex::new(lines.iter().map(|s| s.to_string()).collect()),
            ..Says::default()
        })
    }

    fn scanning_only(lines: &[&str]) -> Arc<Says> {
        Arc::new(Says {
            lines: Mutex::new(lines.iter().map(|s| s.to_string()).collect()),
            hears: AtomicBool::new(true),
            ..Says::default()
        })
    }

    fn next(&self) -> Transcript {
        Transcript::Words(self.lines.lock().unwrap().pop_front().unwrap_or_default())
    }

    fn calls(&self) -> usize {
        self.heard.lock().unwrap().len()
    }
}

impl Transcriber for Says {
    fn transcribe(&self, pcm: &[f32]) -> Result<Transcript> {
        if self.model_hears() && !self.reads_all {
            return Ok(Transcript::NotTranscribed);
        }
        std::thread::sleep(self.takes);
        self.scan(pcm)
    }

    fn scan(&self, pcm: &[f32]) -> Result<Transcript> {
        if self.scans_slowly {
            std::thread::sleep(self.takes);
        }
        self.heard.lock().unwrap().push(pcm.len());
        Ok(self.next())
    }

    fn model_hears(&self) -> bool {
        self.hears.load(Ordering::SeqCst)
    }
}

const S: usize = 16_000;

async fn rig(wake: WakeMode, says: Arc<Says>) -> (Arc<EarRig>, Ctl) {
    rig_for(wake, says, "hey goose").await
}

async fn rig_for(wake: WakeMode, says: Arc<Says>, phrase: &str) -> (Arc<EarRig>, Ctl) {
    let capture = ScriptedCapture::new(vec![0.0; S * 600], 20).paced(1);
    let (mic, _owner) = pond_audio::spawn(Box::new(capture), 16_000, 15_000, true);
    let log = Arc::new(Mutex::new(Log::default()));
    let inbox = Arc::new(Mutex::new(VecDeque::new()));
    let pushed = Arc::new(AtomicUsize::new(0));
    let speaking = Arc::new(AtomicBool::new(false));
    let voice = Arc::new(Mutex::new(None));
    let fake = FakeEar {
        log: log.clone(),
        inbox: inbox.clone(),
        pushed: pushed.clone(),
        speaking: speaking.clone(),
        audio: Vec::new(),
        state: State::Wait,
        household: Household::default(),
        voice: voice.clone(),
    };
    let triggers = pond_voice::text::wake_triggers(phrase, &[]);
    let mut cfg = EarConfig::new(wake, triggers, format!("say \"{phrase}\""));
    let attended = Arc::new(AtomicUsize::new(0));
    let attended_for = Arc::new(AtomicUsize::new(0));
    let held_for_a_turn = Arc::new(AtomicUsize::new(0));
    cfg.attending = Some({
        let (attended, attended_for) = (attended.clone(), attended_for.clone());
        let held_for_a_turn = held_for_a_turn.clone();
        Arc::new(move |span: Duration| {
            attended.fetch_add(1, Ordering::SeqCst);
            attended_for.fetch_max(span.as_millis() as usize, Ordering::SeqCst);
            if span == crate::worker::QUIET_UNTIL_THE_TURN {
                held_for_a_turn.fetch_add(1, Ordering::SeqCst);
            }
        })
    });
    let rig = EarRig::with_hearing(cfg, Box::new(fake), mic.clone(), says).unwrap();
    let ctl = Ctl {
        log,
        inbox,
        pushed,
        speaking,
        mic,
        voice,
        attended,
        attended_for,
        held_for_a_turn,
    };
    ctl.until("two seconds of audio", |_, at| at >= 2 * S).await;
    (rig, ctl)
}

async fn bounded<T>(what: &str, f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), f)
        .await
        .unwrap_or_else(|_| panic!("{what} never finished"))
}

fn wake(start: usize, end: usize) -> Event {
    Event::Wake {
        t: 0.0,
        p: 0.99,
        start,
        end,
        who: None,
        score: f32::NAN,
    }
}

/// An utterance that is speech from end to end.
fn utterance(start: usize, end: usize) -> Event {
    spoken(start, end, end - start)
}

fn spoken(start: usize, end: usize, voiced: usize) -> Event {
    Event::Utterance {
        t: 0.0,
        start,
        end,
        voiced,
    }
}

fn segment(start: usize, end: usize) -> Event {
    Event::Segment {
        t: 0.0,
        start,
        end,
        voiced: end - start,
        cut: false,
    }
}

fn barge(start: usize, end: usize, who: Option<&str>) -> Event {
    Event::BargeIn {
        t: 0.0,
        start,
        end,
        who: who.map(str::to_string),
        score: f32::NAN,
    }
}

#[tokio::test]
async fn a_hey_goose_wake_hands_over_its_endpointed_request_and_records_nothing_twice() {
    let says = Says::new(&["Hey goose, what time is it?"]);
    let (rig, ctl) = rig(WakeMode::HeyGoose, says.clone()).await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(wake(at - S, at - S / 2));
    ctl.emit(utterance(at - S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    assert!(activation.endpointed);
    assert!(activation.speaker.is_none());
    let wav = activation.captured_audio.unwrap();
    assert_eq!(
        wav.len(),
        44 + 2 * S,
        "the endpointed utterance, as 16-bit WAV"
    );

    rig.prime_with_captured(wav);
    let heard = bounded("the listen", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some("what time is it?"));
    assert!(
        ctl.listens().is_empty(),
        "the ear was asked to listen again"
    );
    assert_eq!(
        *says.heard.lock().unwrap(),
        vec![S],
        "one transcription, of the utterance"
    );
}

#[tokio::test]
async fn a_follow_up_listens_from_now_and_ends_on_an_utterance_or_silence() {
    let says = Says::new(&["and tomorrow?"]);
    let (rig, ctl) = rig(WakeMode::HeyGoose, says).await;
    let before = ctl.at();
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the ear to listen", |l, _| l.listens.len() == 1)
        .await;
    let from = ctl.listens()[0];
    assert!(
        from >= before && from <= ctl.at(),
        "listened from {from}, before {before}"
    );
    ctl.emit(utterance(from, ctl.at()));
    let heard = bounded("the follow-up", listening).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some("and tomorrow?"));

    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the second listen", |l, _| l.listens.len() == 2)
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the silent listen", listening)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        heard.as_deref(),
        Some(""),
        "silence sends the loop back to the wake word"
    );
}

#[tokio::test]
async fn the_recording_behind_a_request_is_handed_over_once_and_never_for_silence() {
    let says = Says::new(&["and tomorrow?"]);
    let (rig, ctl) = rig(WakeMode::HeyGoose, says).await;
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the ear to listen", |l, _| l.listens.len() == 1)
        .await;
    let from = ctl.listens()[0];
    let to = ctl.at();
    ctl.emit(utterance(from, to));
    let heard = bounded("the request", listening).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some("and tomorrow?"));
    let recording = rig.take_heard_audio().expect("the request's recording");
    assert_eq!(
        recording.voiced_ms,
        Some(((to - from) * 1000 / S) as u32),
        "how much of it is speech goes with it"
    );
    let decoded = pond_voice::dsp::decode_wav(&recording.wav).unwrap();
    assert_eq!(decoded.sample_rate, 16_000);
    assert_eq!(decoded.samples.len(), to - from, "the utterance, as heard");
    assert!(rig.take_heard_audio().is_none(), "handed over once");

    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the second listen", |l, _| l.listens.len() == 2)
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the silent listen", listening)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    assert!(rig.take_heard_audio().is_none(), "nothing was said");
}

#[tokio::test]
async fn speech_the_transcriber_cannot_word_reaches_only_a_model_that_hears() {
    for forward in [true, false] {
        let says = Arc::new(Says {
            hears: AtomicBool::new(forward),
            reads_all: true,
            ..Says::default()
        });
        let (rig, ctl) = rig(WakeMode::HeyGoose, says).await;
        let listening = tokio::spawn({
            let rig = rig.clone();
            async move { rig.listen().await }
        });
        ctl.until("the ear to listen", |l, _| l.listens.len() == 1)
            .await;
        let from = ctl.listens()[0];
        ctl.until("a second of speech", |_, at| at >= from + S)
            .await;
        ctl.emit(utterance(from, ctl.at()));
        if !forward {
            ctl.until("the listen after the noise", |l, _| l.listens.len() == 2)
                .await;
            ctl.emit(Event::Silence { t: 0.0 });
        }
        let heard = bounded("the listen", listening).await.unwrap().unwrap();
        match forward {
            true => {
                assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
                assert!(
                    rig.take_heard_audio().is_some(),
                    "the recording goes with it"
                );
            }
            false => {
                assert_eq!(
                    heard.as_deref(),
                    Some(""),
                    "taken for noise, and the silence after it ends the listen"
                );
                assert!(rig.take_heard_audio().is_none());
            }
        }
    }
}

#[test]
fn a_quiet_recording_is_raised_for_the_model_and_silence_is_left_alone() {
    let quiet: Vec<f32> = (0..1600).map(|i| 0.01 * ((i as f32) * 0.3).sin()).collect();
    let (raised, peak, gain) = raised_for_the_model(quiet);
    assert!((peak - 0.01).abs() < 1e-3);
    assert!((gain - 31.6).abs() < 0.1, "capped at 30 dB, got {gain}");
    assert!(raised.iter().all(|v| v.abs() <= 1.0));
    let loud: Vec<f32> = vec![0.9, -0.9];
    assert_eq!(
        raised_for_the_model(loud.clone()),
        (loud, 0.9, 1.0),
        "never turned down"
    );
    let (silent, _, gain) = raised_for_the_model(vec![0.0; 100]);
    assert_eq!((silent.len(), gain), (100, 1.0));
}

#[tokio::test]
async fn only_an_enrolled_voice_over_the_reply_interrupts_it() {
    let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&[])).await;
    let hook = rig.state_hook();
    hook(WorkflowState::Thinking);
    hook(WorkflowState::Speak);
    ctl.until("Think then Speak", |l, _| {
        l.states == [State::Think, State::Speak]
    })
    .await;
    let mut watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    let at = ctl.at();
    ctl.emit(barge(at - 4_800, at, None));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut watch)
            .await
            .is_err(),
        "a voice nobody enrolled interrupted the reply"
    );
    let at = ctl.at();
    ctl.emit(barge(at - 4_800, at, Some("p-ana")));
    let interrupt = bounded("the interrupt", watch).await.unwrap();
    assert_eq!(interrupt.why, InterruptReason::Voice);

    rig.prime_with_onset(interrupt.onset);
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the listen from the onset", |l, _| l.listens.len() == 1)
        .await;
    assert_eq!(
        ctl.listens()[0],
        at - 4_800,
        "the follow-up starts where the voice began"
    );
    ctl.emit(Event::Silence { t: 0.0 });
    let _ = bounded("the follow-up", listening).await;
}

#[tokio::test]
async fn the_wake_word_over_the_reply_interrupts_it_and_its_request_is_the_follow_up() {
    let says = Says::new(&["hey goose stop"]);
    let (rig, ctl) = rig(WakeMode::HeyGoose, says).await;
    let hook = rig.state_hook();
    hook(WorkflowState::Thinking);
    hook(WorkflowState::Speak);
    let watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    ctl.until("Speak", |l, _| l.states.len() == 2).await;
    let at = ctl.at();
    ctl.emit(wake(at - 8_000, at - 1_000));
    let interrupt = bounded("the interrupt", watch).await.unwrap();
    assert_eq!(interrupt.why, InterruptReason::WakeWord);

    // A last Speak from the ended turn must not cancel the listen the wake started.
    hook(WorkflowState::Speak);
    hook(WorkflowState::Listen);
    rig.prime_with_onset(interrupt.onset);
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    ctl.emit(utterance(at - 8_000, ctl.at()));
    let heard = bounded("the follow-up", listening).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some("stop"));
    assert!(
        ctl.listens().is_empty(),
        "the wake's own listen was restarted"
    );
    assert_eq!(
        ctl.log.lock().unwrap().states,
        [State::Think, State::Speak],
        "the ear left Listen after the interrupt"
    );
}

#[tokio::test]
async fn whisper_reads_each_segment_and_a_wake_in_one_hands_over_the_request() {
    let says = Says::new(&["the news at nine", "Hey goose, what's the weather?"]);
    let (rig, ctl) = rig(WakeMode::Segments, says.clone()).await;
    let mut waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let until = Instant::now() + Duration::from_secs(5);
    while says.calls() < 1 {
        assert!(Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut waiting)
            .await
            .is_err(),
        "a segment without the wake phrase woke the pond"
    );
    let at = ctl.at();
    ctl.emit(segment(at - 2 * S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    assert!(activation.endpointed);
    assert_eq!(activation.captured_audio.unwrap().len(), 44 + 4 * S);

    rig.prime_with_captured(Vec::new());
    let heard = bounded("the listen", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some("what's the weather?"));
    assert_eq!(
        says.calls(),
        2,
        "the segment's own transcript is the request"
    );
    assert!(ctl.listens().is_empty());
}

/// In a room that never pauses the cap cuts the segment mid-request: the wake is heard at the cut,
/// and the request is endpointed whole from the wake rather than ending where the cut fell.
#[tokio::test]
async fn a_wake_in_a_cut_segment_hears_the_request_out() {
    let says = Says::new(&[
        "Hey goose, remind me tomorrow",
        "Hey goose, remind me tomorrow to call the plumber about the sink.",
    ]);
    let (rig, ctl) = rig(WakeMode::Segments, says.clone()).await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    let start = at - 2 * S;
    ctl.emit(Event::Segment {
        t: 0.0,
        start,
        end: at,
        voiced: at - start,
        cut: true,
    });
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    ctl.until("the ear to listen from the wake", |l, _| {
        l.listens == [start]
    })
    .await;
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    ctl.emit(utterance(start, ctl.at()));
    let heard = bounded("the request", listening).await.unwrap().unwrap();
    assert_eq!(
        heard.as_deref(),
        Some("remind me tomorrow to call the plumber about the sink.")
    );
    assert_eq!(ctl.listens(), vec![start], "one listen, from the wake");
}

#[tokio::test]
async fn a_segment_that_is_only_the_wake_phrase_listens_for_the_request_after_it() {
    // The nano's tiny.en heard a 0.55 s wake as "Hey goose." eight times over.
    for opening in ["Hey goose.", "Hey goose. Hey goose. Hey goose."] {
        let says = Says::new(&[opening, "set a timer for ten minutes"]);
        let (rig, ctl) = rig(WakeMode::Segments, says.clone()).await;
        let waiting = tokio::spawn({
            let rig = rig.clone();
            async move { rig.wait_for_activation_with_audio().await }
        });
        let at = ctl.at();
        ctl.emit(segment(at - S, at));
        let activation = bounded("the wake", waiting).await.unwrap().unwrap();
        rig.prime_with_captured(activation.captured_audio.unwrap());
        let listening = tokio::spawn({
            let rig = rig.clone();
            async move { rig.listen().await }
        });
        ctl.until("the listen after the phrase", |l, _| l.listens.len() == 1)
            .await;
        assert_eq!(
            ctl.listens(),
            vec![at],
            "{opening}: listens from where the phrase ended"
        );
        ctl.emit(utterance(at, ctl.at()));
        let heard = bounded("the request", listening).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some("set a timer for ten minutes"));
        assert_eq!(says.calls(), 2);
    }
}

/// The nano woke itself five times telling a story about Goosey Goose: the canceller left
/// enough of the reply for Whisper, and these are two of the segments it transcribed.
#[tokio::test]
async fn the_ponds_own_words_heard_back_never_interrupt_its_reply() {
    let says = Says::new(&[
        "Goosey Goose left a pond.",
        "since the lock story about Goosey. Goose leaving the pilot has been delivered",
        "Goose, stop.",
    ]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    let hook = rig.state_hook();
    let spoken = rig.spoken_hook();
    hook(WorkflowState::Thinking);
    spoken("Once upon a time, Goosey Goose left the pond to see the wide world.");
    hook(WorkflowState::Speak);
    spoken("Since the long story about Goosey Goose leaving the pond has been delivered, shall I tell another?");
    ctl.until("Think then Speak", |l, _| {
        l.states == [State::Think, State::Speak]
    })
    .await;
    let mut watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    for n in 1..=2 {
        let at = ctl.at();
        ctl.emit(segment(at - S, at));
        let until = Instant::now() + Duration::from_secs(5);
        while says.calls() < n {
            assert!(Instant::now() < until, "segment {n} was never transcribed");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut watch)
                .await
                .is_err(),
            "the pond's own words, heard back, interrupted its reply"
        );
    }
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let interrupt = bounded("the person's interrupt", watch).await.unwrap();
    assert_eq!(interrupt.why, InterruptReason::WakeWord);
}

fn enrolled(ids: &[&str]) -> Household {
    Household {
        prints: ids
            .iter()
            .map(|id| pond_ear::score::Print {
                id: id.to_string(),
                name: id.to_string(),
                embs: vec![vec![1.0, 0.0]],
            })
            .collect(),
        ..Household::default()
    }
}

/// A wake recognised as `waker` (or nobody), then one follow-up heard as `voice`: what the follow-up
/// listen returns, how much was transcribed, and whether it is marked as an unrecognised voice's.
async fn follow_up_after(
    waker: Option<&str>,
    voice: Option<&str>,
) -> (Option<String>, usize, bool) {
    let says = Says::new(&["Goose, what's the weather?", "and tomorrow"]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    rig.set_household(enrolled(&["amina", "zawadi"]));
    *ctl.voice.lock().unwrap() = waker.map(str::to_string);
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    assert_eq!(
        activation.speaker.map(|s| s.profile_id).as_deref(),
        waker,
        "the wake names its speaker"
    );
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("the request", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some("what's the weather?"));
    assert!(!rig.take_unrecognised_follow_up(), "it had its own wake");

    *ctl.voice.lock().unwrap() = voice.map(str::to_string);
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the follow-up listen", |l, _| l.listens.len() == 1)
        .await;
    ctl.emit(utterance(ctl.at() - S, ctl.at()));
    let heard = bounded("the follow-up", listening).await.unwrap().unwrap();
    (heard, says.calls(), rig.take_unrecognised_follow_up())
}

/// While a member teaches the pond their voice, every sentence starts with the wake phrase.
#[tokio::test]
async fn a_paused_ear_hears_no_wake_and_ends_a_waiting_follow_up() {
    let says = Says::new(&["Goose, what's the weather?"]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the follow-up listen", |l, _| l.listens.len() == 1)
        .await;
    rig.pause_until(Some(Instant::now() + Duration::from_secs(60)));
    let heard = bounded("the paused follow-up", listening)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.as_deref(), Some(""), "the waiting follow-up ended");

    let mut waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut waiting)
            .await
            .is_err(),
        "a paused ear woke"
    );
    assert_eq!(says.calls(), 0, "a paused ear transcribed a segment");

    rig.pause_until(None);
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    bounded("the wake after the pause", waiting)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn the_wakers_own_voice_continues_the_conversation() {
    let (heard, calls, unrecognised) = follow_up_after(Some("amina"), Some("amina")).await;
    assert!(!unrecognised);
    assert_eq!(heard.as_deref(), Some("and tomorrow"));
    assert_eq!(calls, 2);
}

/// A short follow-up is often too little for Voice Match to recognise even the waker.
#[tokio::test]
async fn a_follow_up_voice_match_does_not_recognise_continues_the_conversation() {
    let (heard, calls, unrecognised) = follow_up_after(Some("amina"), None).await;
    assert!(unrecognised);
    assert_eq!(heard.as_deref(), Some("and tomorrow"));
    assert_eq!(calls, 2);
}

#[tokio::test]
async fn another_members_voice_is_no_follow_up_and_is_never_transcribed() {
    let (heard, calls, unrecognised) = follow_up_after(Some("amina"), Some("zawadi")).await;
    assert!(!unrecognised);
    assert_eq!(heard.as_deref(), Some(""));
    assert_eq!(calls, 1, "Zawadi's words were never transcribed");
}

#[tokio::test]
async fn a_wake_nobody_was_recognised_for_keeps_every_follow_up() {
    let (heard, calls, unrecognised) = follow_up_after(None, Some("zawadi")).await;
    assert!(!unrecognised, "no member's conversation to go on in");
    assert_eq!(heard.as_deref(), Some("and tomorrow"));
    assert_eq!(calls, 2);
}

#[tokio::test]
async fn the_state_hook_moves_the_ear_with_the_loop_and_listen_is_left_to_listen() {
    let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&[])).await;
    let hook = rig.state_hook();
    for state in [
        WorkflowState::Wait,
        WorkflowState::Listen,
        WorkflowState::Thinking,
        WorkflowState::Speak,
        WorkflowState::Wait,
    ] {
        hook(state);
    }
    ctl.until("four ear states", |l, _| l.states.len() == 4)
        .await;
    assert_eq!(
        ctl.log.lock().unwrap().states,
        [State::Wait, State::Think, State::Speak, State::Wait]
    );
    assert!(ctl.listens().is_empty());
}

#[tokio::test]
async fn the_tap_reaches_the_ear_at_16_khz_ahead_of_the_microphone_it_overlaps() {
    let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&[])).await;
    let tap = rig.tap();
    let before = ctl.at();
    tap(&[0.1; 480], 24_000);
    tap(&[0.1; 480], 24_000);
    ctl.until("both chunks played", |l, _| l.played.len() == 2)
        .await;
    let played = ctl.log.lock().unwrap().played.clone();
    let (at, n) = played[0];
    assert!(
        at >= before,
        "stamped at {at}, before what the ear had heard ({before})"
    );
    assert!((280..=330).contains(&n), "{n} samples for 20 ms at 24 kHz");
    assert_eq!(
        played[1].0,
        at + n,
        "a burst's chunks are stamped end to end"
    );
}

/// Names each call by how it was made, so a test can see which path read the audio.
struct Paths(Mutex<Vec<&'static str>>);

impl Transcriber for Paths {
    fn transcribe(&self, _pcm: &[f32]) -> Result<Transcript> {
        self.0.lock().unwrap().push("transcribe");
        Ok(Transcript::Words(
            "hey goose tell me a story about a pond".into(),
        ))
    }

    fn scan(&self, _pcm: &[f32]) -> Result<Transcript> {
        self.0.lock().unwrap().push("scan");
        Ok(Transcript::Words("hey goose".into()))
    }
}

#[test]
fn the_opening_is_scanned_and_only_a_long_wake_is_transcribed_in_full() {
    let triggers = pond_voice::text::wake_triggers("hey goose", &[]);
    let paths = Paths(Mutex::default());
    let short = Segment {
        start: 0,
        end: 3 * S,
        pcm: vec![0.0; 3 * S],
        voiced: S,
        cut: false,
    };
    let woke = wake_in(&paths, &triggers, short).unwrap().unwrap();
    assert_eq!(woke.transcript.as_deref(), Some("hey goose"));
    assert_eq!(*paths.0.lock().unwrap(), ["scan"]);

    let paths = Paths(Mutex::default());
    let long = Segment {
        start: 0,
        end: 20 * S,
        pcm: vec![0.0; 20 * S],
        voiced: S,
        cut: false,
    };
    let woke = wake_in(&paths, &triggers, long).unwrap().unwrap();
    assert_eq!(
        woke.transcript.as_deref(),
        Some("hey goose tell me a story about a pond")
    );
    assert_eq!(*paths.0.lock().unwrap(), ["scan", "transcribe"]);
}

#[test]
fn a_long_segment_is_matched_on_its_opening_and_transcribed_whole_only_on_a_wake() {
    let says = Says::new(&["some talk show"]);
    let long = Segment {
        start: 0,
        end: 20 * S,
        pcm: vec![0.0; 20 * S],
        voiced: 15 * S,
        cut: false,
    };
    let triggers = pond_voice::text::wake_triggers("hey goose", &[]);
    assert!(wake_in(&*says, &triggers, long).unwrap().is_none());
    assert_eq!(*says.heard.lock().unwrap(), vec![WAKE_SCAN_SECONDS * S]);

    let says = Says::new(&["hey goose", "hey goose tell me a story about a pond"]);
    let long = Segment {
        start: 0,
        end: 20 * S,
        pcm: vec![0.0; 20 * S],
        voiced: S,
        cut: false,
    };
    let woke = wake_in(&*says, &triggers, long).unwrap().unwrap();
    assert_eq!(
        woke.transcript.as_deref(),
        Some("hey goose tell me a story about a pond")
    );
    assert_eq!(
        *says.heard.lock().unwrap(),
        vec![WAKE_SCAN_SECONDS * S, 20 * S]
    );
}

/// The real ear on silence: a follow-up with nothing said ends in silence once the command
/// timeout passes. Uses the pond's Silero when it has been fetched.
#[tokio::test]
async fn the_real_ear_ends_a_quiet_follow_up_with_silence() {
    let Some(silero) = pond_ear::locations::data_dir()
        .map(|d| pond_ear::locations::silero(&d))
        .filter(|p| p.exists())
    else {
        eprintln!("no Silero in the pond's data directory; skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("pond-adapters-ear-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let onnx = dir.join("silero_vad.onnx");
    std::fs::copy(&silero, &onnx).unwrap();
    let vad = load_vad(&onnx).unwrap();
    assert!(
        onnx.with_extension("vmw").exists(),
        "cached as .vmw beside the ONNX"
    );

    let capture = ScriptedCapture::new(vec![0.0; S * 60], 20).paced(1);
    let (mic, _owner) = pond_audio::spawn(Box::new(capture), 16_000, 15_000, true);
    let triggers = pond_voice::text::wake_triggers("hey goose", &[]);
    let cfg = EarConfig::new(WakeMode::HeyGoose, triggers, "say \"hey goose\"");
    let rig = EarRig::start(cfg, vad, mic.clone(), Says::new(&[])).unwrap();
    let heard = bounded("the quiet listen", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    drop(rig);
    mic.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
/// On the nano the reply's tail reached the follow-up as three wordless blips 25 ms apart.
async fn the_blips_a_reply_leaves_never_close_its_follow_up() {
    let says = Says::new(&[
        "Goose, what's the weather?",
        "Thank you.",
        "",
        "Thank you.",
        "and tomorrow?",
    ]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("the request", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some("what's the weather?"));

    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    for blip in 1..=4 {
        ctl.until("the next listen", |l, _| l.listens.len() == blip)
            .await;
        ctl.emit(utterance(ctl.at() - S / 10, ctl.at()));
    }
    let heard = bounded("the follow-up", listening).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some("and tomorrow?"));
}

#[tokio::test]
async fn a_follow_up_that_echoes_the_ponds_reply_is_ignored() {
    let says = Says::new(&["Goose, what's the weather?", "mostly sunny."]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("the request", rig.listen()).await.unwrap();
    assert_eq!(heard.as_deref(), Some("what's the weather?"));

    // The pond speaks its reply.
    rig.spoken_hook()("The forecast in Nairobi today is mostly sunny.");

    let listening = tokio::spawn({
        let rig = rig.clone();
        async move { rig.listen().await }
    });
    ctl.until("the follow-up listen", |l, _| l.listens.len() == 1)
        .await;
    ctl.emit(utterance(ctl.at() - S, ctl.at()));
    let heard = bounded("the follow-up", listening).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""));
}

/// A rig whose requests nobody transcribes, because the chat model hears them.
async fn hearing_rig(wake: WakeMode, openings: &[&str]) -> (Arc<EarRig>, Ctl) {
    rig(wake, Says::scanning_only(openings)).await
}

fn listening(rig: &Arc<EarRig>) -> tokio::task::JoinHandle<Result<Option<String>>> {
    let rig = rig.clone();
    tokio::spawn(async move { rig.listen().await })
}

/// "Hey goose" over the last second, with `voiced` samples of speech after the phrase, handed to
/// the listen as the loop does. Returns that listen and the span the wake covered.
async fn woken(
    rig: &Arc<EarRig>,
    ctl: &Ctl,
    voiced: usize,
) -> (
    tokio::task::JoinHandle<Result<Option<String>>>,
    usize,
    usize,
) {
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(wake(at - S, at - S / 2));
    ctl.emit(spoken(at - S, at, voiced));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    (listening(rig), at - S, at)
}

fn recorded(rig: &EarRig) -> usize {
    let recording = rig.take_heard_audio().expect("a recording");
    pond_voice::dsp::decode_wav(&recording.wav)
        .unwrap()
        .samples
        .len()
}

#[tokio::test]
async fn a_request_in_the_wakes_own_breath_is_that_same_recording() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, start, end) = woken(&rig, &ctl, S / 2).await;
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), end - start, "the wake's own audio");
    assert!(ctl.listens().is_empty(), "nothing more was waited for");
}

#[tokio::test]
async fn a_request_after_a_bare_wake_is_recorded_together_with_it() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, start, end) = woken(&rig, &ctl, 0).await;
    ctl.until("the ear to go on listening", |l, _| l.listens == [start])
        .await;
    let (from, voiced) = ctl.log.lock().unwrap().goes_on[0];
    assert!(from >= end, "the wait for the request counts from now");
    assert_eq!(voiced, 0);
    let to = ctl.at();
    ctl.emit(spoken(start, to, S / 2));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), to - start, "from the wake to the end");
}

/// What it says meanwhile, as a reminder, would be heard as the request.
#[tokio::test]
async fn the_ear_says_so_for_as_long_as_somebody_is_listened_to() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let told = || ctl.attended.load(Ordering::SeqCst);
    assert_eq!(told(), 0, "not while it waits for the wake word");
    let listen = listening(&rig);
    ctl.until("the ear to say it again", |_, _| told() >= 3)
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    bounded("the listen", listen).await.unwrap().unwrap();
    let last = told();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(told(), last, "nor once it is over");
}

/// Whisper can take longer over a request than the ear's last word on it lasts.
#[tokio::test]
async fn a_request_still_being_read_keeps_announcements_waiting_for_its_turn() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let listen = listening(&rig);
    ctl.until("the listen", |l, _| l.listens.len() == 1).await;
    let while_listening = ctl.attended_for.load(Ordering::SeqCst);
    let to = ctl.at();
    ctl.emit(spoken(to - S, to, S));
    bounded("the listen", listen).await.unwrap().unwrap();
    assert!(ctl.attended_for.load(Ordering::SeqCst) > while_listening);
}

/// Whisper loading and reading a long request can outlast one hold.
#[tokio::test]
async fn a_slow_read_goes_on_holding_announcements() {
    let says = Arc::new(Says {
        lines: Mutex::new(["what time is it".to_string()].into()),
        takes: Duration::from_millis(2_500),
        ..Says::default()
    });
    let (rig, ctl) = rig(WakeMode::HeyGoose, says).await;
    let listen = listening(&rig);
    ctl.until("the listen", |l, _| l.listens.len() == 1).await;
    let to = ctl.at();
    ctl.emit(spoken(to - S, to, S));
    let heard = bounded("the listen", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some("what time is it"));
    let held = ctl.held_for_a_turn.load(Ordering::SeqCst);
    assert!(held >= 3, "once when heard and again each second: {held}");
}

/// Music comes back between a reply and its follow-up; only a request pauses it again.
#[test]
fn only_a_listen_with_a_request_in_it_keeps_music_paused() {
    use crate::worker::ListenFrom;
    let at = |asked| ListenFrom::At { sample: 0, asked };
    assert!(ListenFrom::Since(Instant::now()).has_a_request());
    assert!(ListenFrom::GoingOn { start: 0, after: 0 }.has_a_request());
    assert!(at(true).has_a_request());
    assert!(!at(false).has_a_request());
    assert!(!ListenFrom::Now.has_a_request());
}

#[tokio::test]
async fn a_bare_wake_then_silence_is_no_turn() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, ..) = woken(&rig, &ctl, 0).await;
    ctl.until("the ear to go on listening", |l, _| l.listens.len() == 1)
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the quiet listen", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    assert!(rig.take_heard_audio().is_none());
}

#[tokio::test]
async fn a_blip_between_the_wake_and_the_request_costs_neither() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let blip = 2 * 512;
    let (listen, start, _) = woken(&rig, &ctl, blip).await;
    ctl.until("the listen after the wake", |l, _| l.listens == [start])
        .await;
    ctl.emit(spoken(start, ctl.at(), blip));
    ctl.until("the listen after the blip", |l, _| {
        l.listens == [start, start]
    })
    .await;
    let to = ctl.at();
    ctl.emit(spoken(start, to, S / 2));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), to - start);
}

/// Up to six seconds the opening scan is the whole request; past it, nobody read the rest.
#[tokio::test]
async fn a_segment_longer_than_the_scan_keeps_its_request() {
    let (rig, ctl) = hearing_rig(WakeMode::Segments, &["Hey goose, tell me a"]).await;
    ctl.until("nine seconds of audio", |_, at| at >= 9 * S)
        .await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - 7 * S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("the request", listening(&rig))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), 7 * S);
    assert!(ctl.listens().is_empty());
}

/// A captured clip the ear has no place for in its own ring is still the start of the recording.
#[tokio::test]
async fn a_capture_with_too_little_after_the_phrase_opens_the_recording() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    rig.prime_with_captured(pond_ear::wav::encode_wav16(&vec![0.0; S], 16_000));
    let listen = listening(&rig);
    ctl.until("the listen after the capture", |l, _| l.listens.len() == 1)
        .await;
    let to = ctl.at();
    ctl.emit(utterance(to - S / 2, to));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), S + S / 2);
}

/// Two seconds long, and one click in it is all anyone said.
#[tokio::test]
async fn a_noise_on_a_follow_up_starts_no_turn_however_long_its_recording() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let listen = listening(&rig);
    ctl.until("the follow-up listen", |l, _| l.listens.len() == 1)
        .await;
    let to = ctl.at();
    ctl.emit(spoken(to - 2 * S, to, 512));
    ctl.until("the listen after the noise", |l, _| l.listens.len() == 2)
        .await;
    assert_eq!(ctl.listens()[1], to, "nothing of the noise is kept");
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the follow-up", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    assert!(rig.take_heard_audio().is_none());
}

/// The words the wake was matched on are the only ones there are to know the pond's own voice by.
#[tokio::test]
async fn an_unread_wake_is_still_checked_against_the_ponds_own_words() {
    let echo = "Goose left the pond to see the wide world";
    let says = Says::scanning_only(&[echo]);
    let (rig, ctl) = rig_for(WakeMode::Segments, says.clone(), "goose").await;
    ctl.until("nine seconds of audio", |_, at| at >= 9 * S)
        .await;
    let hook = rig.state_hook();
    hook(WorkflowState::Thinking);
    rig.spoken_hook()(echo);
    hook(WorkflowState::Speak);
    ctl.until("Speak", |l, _| l.states.len() == 2).await;
    let mut watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - 7 * S, at));
    assert!(
        tokio::time::timeout(Duration::from_millis(400), &mut watch)
            .await
            .is_err(),
        "the pond's own words interrupted its reply"
    );
    assert_eq!(says.calls(), 1, "the segment was matched");
}

/// The household can change the chat model while the room runs.
#[tokio::test]
async fn whether_the_model_hears_is_asked_for_every_request() {
    let says = Says::scanning_only(&["Hey goose, what time is it?", "Hey goose, thank you."]);
    let (rig, ctl) = rig(WakeMode::HeyGoose, says.clone()).await;
    for (hears, expected) in [
        (false, "what time is it?"),
        (true, UNWORDED_SPEECH),
        (false, "thank you."),
    ] {
        says.hears.store(hears, Ordering::SeqCst);
        let (listen, ..) = woken(&rig, &ctl, S / 2).await;
        let heard = bounded("the request", listen).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some(expected), "hears: {hears}");
    }
}

/// "Hey goose, lights off" can leave 180 ms past the phrase and the ping.
#[tokio::test]
async fn a_short_request_with_nothing_after_it_is_sent_once_the_wait_is_over() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, start, end) = woken(&rig, &ctl, S * 18 / 100).await;
    ctl.until("the ear to go on listening", |l, _| l.listens == [start])
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), end - start, "the wake's own audio");
}

#[tokio::test]
async fn short_words_after_a_wake_add_up_to_a_request() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, start, _) = woken(&rig, &ctl, 0).await;
    ctl.until("the ear to go on listening", |l, _| l.listens == [start])
        .await;
    let stop = S / 5;
    ctl.emit(spoken(start, ctl.at(), stop));
    ctl.until("the listen after the first word", |l, _| {
        l.listens == [start, start]
    })
    .await;
    let to = ctl.at();
    ctl.emit(spoken(start, to, stop));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), to - start);
}

#[tokio::test]
async fn a_click_after_a_bare_wake_is_no_turn() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, ..) = woken(&rig, &ctl, 2 * 512).await;
    ctl.until("the ear to go on listening", |l, _| l.listens.len() == 1)
        .await;
    ctl.emit(Event::Silence { t: 0.0 });
    let heard = bounded("the quiet listen", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    assert!(rig.take_heard_audio().is_none());
}

/// tiny.en can read the phrase and miss a request in another language after it.
#[tokio::test]
async fn speech_after_the_phrase_the_scan_could_not_read_is_still_the_request() {
    let (rig, ctl) = hearing_rig(WakeMode::Segments, &["Hey goose."]).await;
    ctl.until("four seconds of audio", |_, at| at >= 4 * S)
        .await;
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - 3 * S, at));
    let activation = bounded("the wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("the request", listening(&rig))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), 3 * S);
    assert!(ctl.listens().is_empty(), "nothing more was waited for");
}

/// The wake word is anybody's: said while the ear waits for someone else's answer, it is a new
/// request, and it goes back to the loop's wait so the loop learns whose it is.
#[tokio::test]
async fn the_wake_word_in_a_follow_up_opens_a_request_of_its_own() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    rig.set_household(enrolled(&["amina", "zawadi"]));
    let said_by = |who: &str, start, end| {
        *ctl.voice.lock().unwrap() = Some(who.to_string());
        Event::Wake {
            t: 0.0,
            p: 0.99,
            start,
            end,
            who: Some(who.to_string()),
            score: 0.9,
        }
    };
    let wait = |rig: &Arc<EarRig>| {
        let rig = rig.clone();
        tokio::spawn(async move { rig.wait_for_activation_with_audio().await })
    };
    let waiting = wait(&rig);
    let at = ctl.at();
    ctl.emit(said_by("amina", at - S, at - S / 2));
    ctl.emit(spoken(at - S, at, S / 2));
    let activation = bounded("Amina's wake", waiting).await.unwrap().unwrap();
    rig.prime_with_captured(activation.captured_audio.unwrap());
    bounded("her request", listening(&rig))
        .await
        .unwrap()
        .unwrap();

    let follow_up = listening(&rig);
    ctl.until("the follow-up listen", |l, _| l.listens.len() == 1)
        .await;
    let at = ctl.at();
    ctl.emit(said_by("zawadi", at - S, at - S / 2));
    ctl.emit(spoken(at - S, at, S / 2));
    let heard = bounded("the follow-up", follow_up).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""), "it was not Amina's answer");
    let activation = bounded("Zawadi's wake", wait(&rig)).await.unwrap().unwrap();
    assert_eq!(
        activation.speaker.map(|s| s.profile_id).as_deref(),
        Some("zawadi")
    );
    rig.prime_with_captured(activation.captured_audio.unwrap());
    let heard = bounded("his request", listening(&rig)).await.unwrap();
    assert_eq!(heard.unwrap().as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), S);
}

/// Grace's own "hey goose", with `voiced` samples of speech after it, and the listen it opened.
async fn woken_by_grace(
    rig: &Arc<EarRig>,
    ctl: &Ctl,
    voiced: usize,
) -> (tokio::task::JoinHandle<Result<Option<String>>>, usize) {
    rig.set_household(enrolled(&["grace", "halima"]));
    let waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    let at = ctl.at();
    ctl.emit(Event::Wake {
        t: 0.0,
        p: 0.99,
        start: at - S,
        end: at - S / 2,
        who: Some("grace".into()),
        score: 0.9,
    });
    ctl.emit(spoken(at - S, at, voiced));
    let activation = bounded("her wake", waiting).await.unwrap().unwrap();
    assert_eq!(
        activation.speaker.map(|s| s.profile_id).as_deref(),
        Some("grace")
    );
    rig.prime_with_captured(activation.captured_audio.unwrap());
    (listening(rig), at - S)
}

/// Each recording is judged by its own voice, and the last is the request.
#[tokio::test]
async fn a_noise_before_a_follow_up_does_not_say_whose_voice_it_is() {
    for (noise, words, unrecognised) in [(None, Some("amina"), false), (Some("amina"), None, true)]
    {
        let says = Says::new(&["Goose, what's the weather?", "Thank you.", "and tomorrow?"]);
        let (rig, ctl) = rig_for(WakeMode::Segments, says, "goose").await;
        rig.set_household(enrolled(&["amina", "zawadi"]));
        let speaks = |who: Option<&str>| *ctl.voice.lock().unwrap() = who.map(str::to_string);
        speaks(Some("amina"));
        let waiting = tokio::spawn({
            let rig = rig.clone();
            async move { rig.wait_for_activation_with_audio().await }
        });
        let at = ctl.at();
        ctl.emit(segment(at - S, at));
        let activation = bounded("the wake", waiting).await.unwrap().unwrap();
        rig.prime_with_captured(activation.captured_audio.unwrap());
        bounded("the request", rig.listen()).await.unwrap();

        let follow_up = listening(&rig);
        for (nth, who) in [(1, noise), (2, words)] {
            ctl.until("the next listen", |l, _| l.listens.len() == nth)
                .await;
            speaks(who);
            ctl.emit(utterance(ctl.at() - S / 10, ctl.at()));
        }
        let heard = bounded("the follow-up", follow_up).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some("and tomorrow?"));
        assert_eq!(rig.take_unrecognised_follow_up(), unrecognised, "{noise:?}");
    }
}

#[tokio::test]
async fn an_unrecognised_recording_is_marked_and_the_mark_reaches_no_later_listen() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (request, _) = woken_by_grace(&rig, &ctl, S / 2).await;
    bounded("her request", request).await.unwrap().unwrap();
    assert!(!rig.take_unrecognised_follow_up());

    let mut listens = 0;
    for taken in [true, false] {
        let follow_up = listening(&rig);
        listens += 1;
        ctl.until("the follow-up listen", |l, _| l.listens.len() == listens)
            .await;
        let at = ctl.at();
        ctl.emit(spoken(at - S, at, S / 2));
        let heard = bounded("the follow-up", follow_up).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
        if taken {
            assert!(rig.take_unrecognised_follow_up());
            assert!(!rig.take_unrecognised_follow_up(), "handed over once");
        }
    }

    // The last mark was never taken, and the next request has a wake of its own.
    let (request, _) = woken_by_grace(&rig, &ctl, S / 2).await;
    bounded("her next request", request).await.unwrap().unwrap();
    assert!(!rig.take_unrecognised_follow_up());
}

/// Her wake said whose the request is, however little of the rest Voice Match can place.
#[tokio::test]
async fn a_request_that_follows_its_own_wake_is_never_marked() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let (listen, start) = woken_by_grace(&rig, &ctl, 0).await;
    ctl.until("the ear to go on listening", |l, _| l.listens == [start])
        .await;
    ctl.emit(spoken(start, ctl.at(), S / 2));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert!(!rig.take_unrecognised_follow_up());
}

/// The loop keeps the waker it had, so words with no wake over the reply are judged as a follow-up
/// is.
#[tokio::test]
async fn words_over_a_reply_are_marked_when_their_voice_is_not_recognised() {
    for (voice, unrecognised) in [(None, true), (Some("grace"), false)] {
        let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
        let (request, _) = woken_by_grace(&rig, &ctl, S / 2).await;
        bounded("her request", request).await.unwrap().unwrap();
        let hook = rig.state_hook();
        hook(WorkflowState::Thinking);
        hook(WorkflowState::Speak);
        ctl.until("Speak", |l, _| l.states.last() == Some(&State::Speak))
            .await;
        let watch = tokio::spawn({
            let rig = rig.clone();
            async move { rig.wait_for_interrupt().await }
        });
        let at = ctl.at();
        let onset = at - 4_800;
        ctl.emit(barge(onset, at, Some("grace")));
        let interrupt = bounded("the interrupt", watch).await.unwrap();
        rig.prime_with_onset(interrupt.onset);
        *ctl.voice.lock().unwrap() = voice.map(str::to_string);
        let listen = listening(&rig);
        ctl.until("the listen from the onset", |l, _| l.listens == [onset])
            .await;
        ctl.emit(spoken(onset, ctl.at(), S / 2));
        let heard = bounded("what was said", listen).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
        assert_eq!(rig.take_unrecognised_follow_up(), unrecognised, "{voice:?}");
    }
}

/// She may do as the refusal says before it has finished saying it. Nobody else's wake is hers.
#[tokio::test]
async fn a_wake_over_a_reply_is_the_wakers_only_when_the_waker_said_it() {
    for (who, bare, unrecognised) in [
        (Some("grace"), false, false),
        (Some("grace"), true, false),
        (None, false, true),
        (Some("halima"), false, true),
    ] {
        let mut lines = vec!["Hey goose, what's the weather?"];
        match bare {
            true => lines.extend(["Hey goose.", "use the kitchen speaker"]),
            false => lines.push("Hey goose, use the kitchen speaker"),
        }
        lines.push("and louder");
        let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&lines)).await;
        let (request, _) = woken_by_grace(&rig, &ctl, S / 2).await;
        bounded("her request", request).await.unwrap().unwrap();
        let hook = rig.state_hook();
        hook(WorkflowState::Thinking);
        hook(WorkflowState::Speak);
        ctl.until("Speak", |l, _| l.states.last() == Some(&State::Speak))
            .await;
        let watch = tokio::spawn({
            let rig = rig.clone();
            async move { rig.wait_for_interrupt().await }
        });
        let at = ctl.at();
        ctl.emit(Event::Wake {
            t: 0.0,
            p: 0.99,
            start: at - S,
            end: at - S / 2,
            who: who.map(str::to_string),
            score: 0.9,
        });
        let interrupt = bounded("the interrupt", watch).await.unwrap();
        hook(WorkflowState::Listen);
        rig.prime_with_onset(interrupt.onset);
        let listen = listening(&rig);
        ctl.emit(utterance(at - S, at));
        if bare {
            ctl.until("the listen after the phrase", |l, _| l.listens == [at])
                .await;
            ctl.emit(utterance(at, ctl.at()));
        }
        let heard = bounded("what was said", listen).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some("use the kitchen speaker"));
        assert_eq!(
            rig.take_unrecognised_follow_up(),
            unrecognised,
            "{who:?} {bare}"
        );

        // The wake was for that request, not for the next.
        let listens = ctl.listens().len();
        let follow_up = listening(&rig);
        ctl.until("the follow-up listen", |l, _| l.listens.len() > listens)
            .await;
        let from = ctl.at();
        ctl.until("more audio", |_, now| now > from).await;
        ctl.emit(utterance(from, ctl.at()));
        let heard = bounded("the follow-up", follow_up).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some("and louder"));
        assert!(rig.take_unrecognised_follow_up(), "{who:?} {bare}");
    }
}

/// A custom phrase is found in a segment: the whole request, the phrase alone, or a request the
/// segment's cap cut.
#[tokio::test]
async fn a_custom_wake_over_a_reply_is_the_wakers_only_when_the_waker_said_it() {
    const WHOLE: &str = "Hey goose, stop the music";
    for (opening, cut, who, unrecognised) in [
        (WHOLE, false, None, true),
        ("Hey goose.", false, Some("grace"), false),
        ("Hey goose.", false, None, true),
        (WHOLE, true, Some("grace"), false),
        (WHOLE, true, None, true),
    ] {
        let rest = if cut { WHOLE } else { "stop the music" };
        let (rig, ctl) = rig(WakeMode::Segments, Says::new(&[opening, rest])).await;
        rig.set_household(enrolled(&["grace", "halima"]));
        *rig.waker.lock().unwrap() = Some("grace".into());
        let hook = rig.state_hook();
        hook(WorkflowState::Thinking);
        hook(WorkflowState::Speak);
        ctl.until("Speak", |l, _| l.states.last() == Some(&State::Speak))
            .await;
        let watch = tokio::spawn({
            let rig = rig.clone();
            async move { rig.wait_for_interrupt().await }
        });
        *ctl.voice.lock().unwrap() = who.map(str::to_string);
        let at = ctl.at();
        ctl.emit(Event::Segment {
            t: 0.0,
            start: at - S,
            end: at,
            voiced: S,
            cut,
        });
        let interrupt = bounded("the interrupt", watch).await.unwrap();
        *ctl.voice.lock().unwrap() = None;
        hook(WorkflowState::Listen);
        rig.prime_with_onset(interrupt.onset);
        let listen = listening(&rig);
        if cut || opening != WHOLE {
            ctl.until("the listen for the rest", |l, _| l.listens.len() == 1)
                .await;
            let start = if cut { at - S } else { at };
            ctl.emit(utterance(start, ctl.at()));
        }
        let heard = bounded("the request", listen).await.unwrap().unwrap();
        assert_eq!(heard.as_deref(), Some("stop the music"));
        assert_eq!(
            rig.take_unrecognised_follow_up(),
            unrecognised,
            "{opening} {cut} {who:?}"
        );
    }
}

/// With no wake word to wait for, nobody would collect the wake: it stays part of the listen.
#[tokio::test]
async fn a_loop_that_never_waits_for_a_wake_hears_it_as_speech() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let listen = listening(&rig);
    ctl.until("the listen", |l, _| l.listens.len() == 1).await;
    let at = ctl.at();
    ctl.emit(wake(at - S, at - S / 2));
    ctl.emit(spoken(at - S, at, S / 2));
    let heard = bounded("the request", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
}

/// The reply was playing until the interrupt, so its end is after the words that interrupted it.
#[tokio::test]
async fn a_voice_over_a_playing_reply_is_heard_from_its_first_word() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    let hook = rig.state_hook();
    hook(WorkflowState::Thinking);
    hook(WorkflowState::Speak);
    rig.tap()(&vec![0.1; 24_000], 24_000);
    ctl.until("the reply to play", |l, _| {
        l.states.len() == 2 && !l.played.is_empty()
    })
    .await;
    let watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    let at = ctl.at();
    let onset = at - 4_800;
    ctl.emit(barge(onset, at, Some("p-ana")));
    let interrupt = bounded("the interrupt", watch).await.unwrap();
    rig.prime_with_onset(interrupt.onset);
    let listen = listening(&rig);
    ctl.until("the listen from the onset", |l, _| l.listens == [onset])
        .await;
    assert_eq!(
        ctl.log.lock().unwrap().goes_on[0].1,
        4_800,
        "the words that interrupted are speech already heard"
    );
    let to = ctl.at();
    ctl.emit(spoken(onset, to, 4_800));
    let heard = bounded("what was said", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(UNWORDED_SPEECH));
    assert_eq!(recorded(&rig), to - onset);
}

/// With a custom phrase the request is whole before the interrupt, so it began under the reply.
#[tokio::test]
async fn a_custom_wake_phrase_over_a_playing_reply_keeps_its_request() {
    let (rig, ctl) = rig(
        WakeMode::Segments,
        Says::new(&["Hey goose, stop the music"]),
    )
    .await;
    let hook = rig.state_hook();
    hook(WorkflowState::Thinking);
    hook(WorkflowState::Speak);
    rig.tap()(&vec![0.1; 24_000], 24_000);
    ctl.until("the reply to play", |l, _| {
        l.states.len() == 2 && !l.played.is_empty()
    })
    .await;
    let watch = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_interrupt().await }
    });
    let at = ctl.at();
    ctl.emit(segment(at - S, at));
    let interrupt = bounded("the interrupt", watch).await.unwrap();
    rig.prime_with_onset(interrupt.onset);
    let heard = bounded("the request", listening(&rig))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heard.as_deref(), Some("stop the music"));
    assert!(ctl.listens().is_empty(), "nothing had to be said again");
}

/// A reply can end with a question while a member is teaching the pond their voice.
#[tokio::test]
async fn a_listen_asked_for_while_paused_ends_at_once() {
    let (rig, ctl) = hearing_rig(WakeMode::HeyGoose, &[]).await;
    rig.pause_until(Some(Instant::now() + Duration::from_secs(60)));
    let listen = listening(&rig);
    let at = ctl.at();
    ctl.emit(utterance(at - S, at));
    let heard = bounded("the paused listen", listen).await.unwrap().unwrap();
    assert_eq!(heard.as_deref(), Some(""));
    assert!(ctl.listens().is_empty(), "the ear never began to listen");
}

const QUIET: Duration = Duration::from_millis(150);

/// Waits for the ear to be quiet, or not. A stalled thread only delays it: without a touch
/// `quiet_for` never comes down again.
async fn until_quiet(rig: &EarRig, quiet: bool, why: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while (rig.quiet_for() >= QUIET) != quiet {
        assert!(Instant::now() < deadline, "quiet should be {quiet}: {why}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn the_ear_is_not_quiet_from_a_requests_first_word_until_it_is_answered() {
    let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&["Hey goose, add milk"])).await;
    let rest = QUIET * 2;
    until_quiet(&rig, true, "nobody has spoken").await;
    ctl.speaking.store(true, Ordering::SeqCst);
    tokio::time::sleep(rest).await;
    until_quiet(&rig, false, "somebody is speaking").await;
    let mut waiting = tokio::spawn({
        let rig = rig.clone();
        async move { rig.wait_for_activation_with_audio().await }
    });
    // A pause inside the request: no speech, and the loop still waits for the wake.
    ctl.emit(wake(ctl.at() - S, ctl.at()));
    ctl.speaking.store(false, Ordering::SeqCst);
    assert!(tokio::time::timeout(rest, &mut waiting).await.is_err());
    until_quiet(&rig, false, "its request is being endpointed").await;
    ctl.emit(utterance(ctl.at() - S, ctl.at()));
    bounded("the wake", waiting).await.unwrap().unwrap();
    until_quiet(&rig, true, "the loop has the request").await;
    let hook = rig.state_hook();
    hook(WorkflowState::Speak);
    tokio::time::sleep(rest).await;
    until_quiet(&rig, false, "it is being answered").await;
    hook(WorkflowState::Wait);
    until_quiet(&rig, true, "the answer is over").await;
}

/// "Hey goose" said again while the first request is still being read ends with that turn.
#[tokio::test]
async fn a_wake_the_turn_overtook_does_not_keep_the_ear_from_being_quiet() {
    let (rig, ctl) = rig(WakeMode::HeyGoose, Says::new(&[])).await;
    until_quiet(&rig, true, "nobody has spoken").await;
    let hook = rig.state_hook();
    hook(WorkflowState::Listen);
    ctl.emit(wake(ctl.at() - S, ctl.at()));
    until_quiet(&rig, false, "it is being endpointed").await;
    hook(WorkflowState::Thinking);
    hook(WorkflowState::Wait);
    until_quiet(&rig, true, "the turn it was said over has ended").await;
}

#[tokio::test]
async fn the_ear_is_not_quiet_while_a_segment_is_matched() {
    let says = Arc::new(Says {
        takes: Duration::from_secs(2),
        scans_slowly: true,
        ..Says::default()
    });
    let (rig, ctl) = rig(WakeMode::Segments, says).await;
    ctl.emit(segment(ctl.at() - S, ctl.at()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(rig.quiet_for() < QUIET, "Whisper is still reading it");
    until_quiet(&rig, true, "it held no wake phrase").await;
}
