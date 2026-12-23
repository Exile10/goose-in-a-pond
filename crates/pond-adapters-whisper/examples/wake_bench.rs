//! The "hey goose" CNN beside Whisper's segment wake, on the same audio: does the CNN hear what
//! Whisper hears, and nothing more? Both run as serve runs them: Whisper reads the opening of each
//! Silero segment, the CNN scores every 80 ms.
//!
//! wake_bench record DIR [--device NAME]    say scripted trials into this computer's microphone
//!   [--member NAME] [--condition TEXT]     who speaks, and how ("far", "tv on"), kept beside each
//! wake_bench score DIR|WAV...              both detectors on recordings (a DIR from `record`)
//!   [--talk WAV]...  hours of TV or talk in which nobody says the phrase: false wakes per hour
//!   [--json OUT]     the same numbers as a file, with the models they belong to
//! wake_bench listen [--minutes M] [--save WAV]   both detectors live on the microphone
//! wake_bench derive IN.bin OUT.bin         the room's wake-only Whisper from a full model
//!   [--model ggml.bin] [--silero silero_vad.onnx] [--names "Ann,Bo"] [--rung neon-f32]
//!   [--wake-model hey-goose.onnx] [--threshold 0.97]   another CNN, or another cut on it
//!   [--greedy]   decode each opening greedily over the clip's own length, not beam-5 over 30 s
//!   [--whisper-log]   print whisper.cpp's own account of its buffers
//!
//! Whisper defaults to base.en, the nano's, from the pond's data directory.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use pond_adapters_whisper::{TranscribeOpts, WhisperRsInput};
use pond_ear::ear::WakeConfig;
use pond_ear::{Ear, Event, Household};

const RATE: usize = 16_000;
const WAKE_SCAN_SECONDS: usize = pond_adapters_ear::WAKE_SCAN_SECONDS;
const THRESHOLDS: [f32; 7] = [0.97, 0.95, 0.90, 0.80, 0.70, 0.50, 0.30];
/// A segment's CNN score is the best hop from its start to this long after its end: the CNN
/// scores a window ending at the hop, so the phrase's last hop lands after the speech.
const HOP_REACH: (f64, f64) = (0.1, 0.6);
/// The ear raises one wake for this long, whatever the CNN scores (`WakeCnn::cooldown_s`).
const WAKE_COOLDOWN_S: f64 = 2.0;
/// The least that can clear the CNN: at under one false wake an hour, minutes of talk show none.
const ENOUGH_SPEECH_S: f64 = 3600.0;
const ENOUGH_WAKE_LINES: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Label {
    Wake,
    Near,
    Other,
    /// A long recording in which nobody says the phrase.
    Talk,
}

impl Label {
    fn name(self) -> &'static str {
        match self {
            Label::Wake => "wake",
            Label::Near => "near",
            Label::Other => "other",
            Label::Talk => "talk",
        }
    }

    fn parse(s: &str) -> Option<Label> {
        match s {
            "wake" => Some(Label::Wake),
            "near" => Some(Label::Near),
            "other" => Some(Label::Other),
            "talk" => Some(Label::Talk),
            _ => None,
        }
    }
}

/// One clip as both detectors judged it.
struct Row {
    label: Option<Label>,
    member: String,
    condition: String,
    seconds: f64,
    /// Of those, the seconds in which somebody speaks.
    speech_s: f64,
    /// Speech segments Whisper woke on.
    whisper: usize,
    /// The CNN's best score.
    cnn: f32,
    /// Wakes the CNN raises at the threshold in use, its cooldown applied.
    cnn_wakes: usize,
}

struct Trial {
    label: Label,
    say: &'static str,
    how: &'static str,
    seconds: f32,
}

const fn t(label: Label, say: &'static str, how: &'static str, seconds: f32) -> Trial {
    Trial {
        label,
        say,
        how,
        seconds,
    }
}

use Label::{Near, Other, Wake};

/// "Near" lines sound like the phrase without saying it. Whisper's triggers for "hey goose"
/// include "goose" alone, so it wakes on some of them by design; they are reported apart.
const TRIALS: &[Trial] = &[
    t(Wake, "Hey goose.", "", 4.0),
    t(Other, "What's for dinner tonight?", "", 4.0),
    t(Wake, "Hey goose, what time is it?", "", 4.0),
    t(Near, "The goose is in the garden.", "", 4.0),
    t(Wake, "Hey goose, turn off the kitchen lights.", "", 4.5),
    t(Other, "Can you pass me the remote?", "", 4.0),
    t(Near, "Hey, good news!", "", 4.0),
    t(
        Wake,
        "Hey goose ... set a timer for ten minutes.",
        "pause after \"hey goose\"",
        6.0,
    ),
    t(Other, "I'll be back in five minutes.", "", 4.0),
    t(Wake, "Hey goose.", "quietly", 4.0),
    t(Near, "Hey Bruce, how's it going?", "", 4.0),
    t(Wake, "Hey goose, what's the weather tomorrow?", "", 4.5),
    t(Other, "The meeting moved to Thursday.", "", 4.0),
    t(
        Wake,
        "Hey goose, play some music.",
        "from across the room",
        6.0,
    ),
    t(Near, "I saw a goose by the lake.", "", 4.0),
    t(
        Wake,
        "Hey goose what's on my calendar",
        "fast, as one word",
        4.0,
    ),
    t(Other, "Did you feed the cat?", "", 4.0),
    t(Near, "Hey Gus, come here.", "", 4.0),
    t(Wake, "So, hey goose, add milk to the list.", "", 4.5),
    t(Other, "Where did I leave my keys?", "", 4.0),
    t(Wake, "Hey goose!", "loudly", 4.0),
    t(Near, "Hey, juice please.", "", 4.0),
    t(Wake, "Hey goose, how are you today?", "", 4.5),
    t(Other, "It's going to rain this afternoon.", "", 4.0),
    t(Near, "Okay goose, what time is it?", "", 4.0),
    t(Wake, "Hey goose, stop.", "", 4.0),
    t(Other, "Turn the volume down a bit.", "", 4.0),
    t(Near, "What a wild goose chase.", "", 4.0),
    t(Wake, "Hey goose, remind me to call mum at six.", "", 5.0),
    t(Other, "Let's go for a walk later.", "", 4.0),
    t(Near, "Hey, you goofs.", "", 4.0),
    t(Wake, "Hey goose.", "with your back to the computer", 5.0),
    t(Other, "That song is really catchy.", "", 4.0),
    t(Wake, "Hey goose, what did I ask you yesterday?", "", 5.0),
    t(Near, "Hey Ruth, close the door.", "", 4.0),
    t(Wake, "Hey goose, good night.", "", 4.0),
];

struct Opts {
    model: PathBuf,
    silero: PathBuf,
    names: Vec<String>,
    device: Option<String>,
    rung: Option<pond_ear::Rung>,
    greedy: bool,
    minutes: Option<f64>,
    save: Option<PathBuf>,
    wake_model: Option<PathBuf>,
    threshold: f32,
    member: String,
    condition: String,
    talk: Vec<PathBuf>,
    json: Option<PathBuf>,
    rest: Vec<String>,
}

fn opts(args: &[String]) -> Result<Opts> {
    let data = pond_ear::locations::data_dir().context("no data directory; set POND_DATA_DIR")?;
    let mut o = Opts {
        model: data.join("models").join("ggml-base.en.bin"),
        silero: pond_ear::locations::silero(&data),
        names: Vec::new(),
        device: None,
        rung: None,
        greedy: false,
        minutes: None,
        save: None,
        wake_model: None,
        threshold: pond_ear::wake::HEY_GOOSE_THRESHOLD,
        member: String::new(),
        condition: String::new(),
        talk: Vec::new(),
        json: None,
        rest: Vec::new(),
    };
    let mut a = args.iter();
    while let Some(k) = a.next() {
        let mut v = || {
            a.next()
                .cloned()
                .ok_or_else(|| anyhow!("{k} needs a value"))
        };
        match k.as_str() {
            "--model" => o.model = PathBuf::from(v()?),
            "--silero" => o.silero = PathBuf::from(v()?),
            "--names" => {
                o.names = v()?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "--device" => o.device = Some(v()?),
            "--rung" => {
                let name = v()?;
                o.rung = Some(
                    pond_ear::Rung::from_name(&name)
                        .filter(pond_ear::Rung::available)
                        .ok_or_else(|| anyhow!("no rung {name} on this CPU"))?,
                );
            }
            "--greedy" => o.greedy = true,
            "--whisper-log" => {}
            "--minutes" => o.minutes = Some(v()?.parse()?),
            "--save" => o.save = Some(PathBuf::from(v()?)),
            "--wake-model" => o.wake_model = Some(PathBuf::from(v()?)),
            "--threshold" => o.threshold = v()?.parse()?,
            "--member" => o.member = one_line(v()?),
            "--condition" => o.condition = one_line(v()?),
            "--talk" => o.talk.push(PathBuf::from(v()?)),
            "--json" => o.json = Some(PathBuf::from(v()?)),
            _ if k.starts_with("--") => bail!("unknown option {k}"),
            _ => o.rest.push(k.clone()),
        }
    }
    for (what, p) in [("Whisper model", &o.model), ("Silero", &o.silero)] {
        if !p.exists() {
            bail!("{what} not found at {}", p.display());
        }
    }
    Ok(o)
}

/// A value for one column of `trials.tsv`.
fn one_line(s: String) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One stretch of speech as both detectors judged it.
struct Seg {
    start: f64,
    end: f64,
    opening: String,
    whisper: bool,
    whisper_ms: u128,
    cnn: f32,
}

/// Both detectors fed in lockstep, so a recording and the live microphone are judged alike.
struct Pair<'a> {
    bench: &'a Bench,
    segmenter: Ear,
    cnn: Ear,
    whole: Vec<f32>,
    buf: Vec<f32>,
    events: Vec<Event>,
    hops: Vec<(f64, f32)>,
    pending: Vec<(usize, usize)>,
    segs: Vec<Seg>,
}

impl<'a> Pair<'a> {
    fn new(bench: &'a Bench) -> Result<Pair<'a>> {
        Ok(Pair {
            bench,
            segmenter: bench.ear(true)?,
            cnn: bench.ear(false)?,
            whole: Vec::new(),
            buf: Vec::new(),
            events: Vec::new(),
            hops: Vec::new(),
            pending: Vec::new(),
            segs: Vec::new(),
        })
    }

    /// Feed `pcm`; returns how many segments were judged.
    fn push(&mut self, pcm: &[f32]) -> Result<usize> {
        for chunk in pcm.chunks(RATE / 10) {
            self.events.clear();
            let from = self.segmenter.front().samples();
            self.segmenter.push_into(chunk, &mut self.events);
            self.segmenter
                .audio(from, self.segmenter.front().samples(), &mut self.buf);
            self.whole.extend_from_slice(&self.buf);
            self.cnn.push(chunk);
            self.hops.extend(self.cnn.take_scores());
            for ev in self.events.drain(..) {
                if let Event::Segment { start, end, .. } = ev {
                    self.pending.push((start, end));
                }
            }
        }
        let now = self.hops.last().map(|h| h.0).unwrap_or(0.0);
        let ready: Vec<(usize, usize)> = self
            .pending
            .iter()
            .copied()
            .filter(|&(_, e)| secs(e) + HOP_REACH.1 <= now)
            .collect();
        self.pending.retain(|p| !ready.contains(p));
        for &(s, e) in &ready {
            let seg = self.judge(s, e)?;
            self.segs.push(seg);
        }
        Ok(ready.len())
    }

    /// Flush the last segment with a quiet tail, as a speaker falling silent would.
    fn finish(&mut self) -> Result<()> {
        self.push(&vec![0.0; RATE * 2])?;
        let rest: Vec<(usize, usize)> = self.pending.drain(..).collect();
        for (s, e) in rest {
            let seg = self.judge(s, e)?;
            self.segs.push(seg);
        }
        Ok(())
    }

    fn judge(&self, s: usize, e: usize) -> Result<Seg> {
        let pcm = &self.whole[s.min(self.whole.len())..e.min(self.whole.len())];
        let scan = pcm.len().min(WAKE_SCAN_SECONDS * RATE);
        let started = Instant::now();
        let opening = self.bench.whisper.transcribe_pcm_with(
            &pcm[..scan],
            self.bench.scan,
            self.bench.prompt.as_deref(),
        )?;
        let whisper_ms = started.elapsed().as_millis();
        let (from, to) = (secs(s) - HOP_REACH.0, secs(e) + HOP_REACH.1);
        Ok(Seg {
            start: secs(s),
            end: secs(e),
            whisper: pond_voice::text::heard_wake(&opening, &self.bench.triggers),
            opening,
            whisper_ms,
            cnn: peak(&self.hops, from, to),
        })
    }

    fn cnn_peak(&self) -> f32 {
        peak(&self.hops, f64::MIN, f64::MAX)
    }
}

fn secs(sample: usize) -> f64 {
    sample as f64 / RATE as f64
}

/// Wakes in `hops` at `threshold`: once over it, none for `cooldown` seconds, as in the ear.
fn wakes(hops: &[(f64, f32)], threshold: f32, cooldown: f64) -> usize {
    let mut quiet_until = f64::MIN;
    let mut n = 0;
    for &(t, p) in hops {
        if p >= threshold && t >= quiet_until {
            n += 1;
            quiet_until = t + cooldown;
        }
    }
    n
}

fn peak(hops: &[(f64, f32)], from: f64, to: f64) -> f32 {
    hops.iter()
        .filter(|h| h.0 >= from && h.0 <= to)
        .map(|h| h.1)
        .fold(0.0, f32::max)
}

/// What the ear with the CNN held, and the time it took over every clip.
#[derive(Default)]
struct Spent {
    bytes: usize,
    ns: u64,
    wake_ns: u64,
}

impl Spent {
    fn add(&mut self, pair: &Pair) {
        let parts = pair.cnn.parts();
        self.bytes = parts.iter().map(|p| p.bytes.total()).sum();
        for part in &parts {
            self.ns += part.ns;
            if part.role == "wake" {
                self.wake_ns += part.ns;
            }
        }
    }
}

struct Bench {
    whisper: WhisperRsInput,
    triggers: Vec<String>,
    prompt: Option<String>,
    silero: PathBuf,
    rung: Option<pond_ear::Rung>,
    wake_model: Option<PathBuf>,
    threshold: f32,
    scan: TranscribeOpts,
    model: String,
    load_ms: u128,
    whisper_mb: Option<f64>,
}

impl Bench {
    fn new(o: &Opts) -> Result<Bench> {
        let mb = || pond_adapters_ear::process_memory().map(|m| m.footprint as f64 / 1e6);
        let before = mb();
        let (mic, _owner) = pond_audio::spawn(
            Box::new(pond_audio::testing::ScriptedCapture::silence(0, 20)),
            pond_audio::CAPTURE_RATE_HZ,
            5_000,
            true,
        );
        let started = Instant::now();
        let whisper = WhisperRsInput::new(o.model.clone(), mic)?;
        let load_ms = started.elapsed().as_millis();
        let whisper_mb = before.zip(mb()).map(|(b, a)| a - b);
        Ok(Bench {
            whisper,
            triggers: pond_voice::text::wake_triggers("hey goose", &[]),
            prompt: pond_core::models::domain::speech_prompt::room_prompt("hey goose", &o.names),
            silero: o.silero.clone(),
            rung: o.rung,
            wake_model: o.wake_model.clone(),
            threshold: o.threshold,
            scan: match o.greedy {
                true => TranscribeOpts::wake_word(),
                false => TranscribeOpts::segment_scan(),
            },
            model: o
                .model
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            load_ms,
            whisper_mb,
        })
    }

    fn ear(&self, segments: bool) -> Result<Ear> {
        let mut wake = WakeConfig::hey_goose().map_err(|e| anyhow!("{e}"))?;
        wake.threshold = self.threshold;
        if let Some(path) = &self.wake_model {
            wake.model = pond_ear::ModelFile::read(path).map_err(|e| anyhow!("{e}"))?;
        }
        let mut cfg = pond_ear::Config::new(wake, pond_adapters_ear::load_vad(&self.silero)?);
        cfg.segments = segments;
        if let Some(rung) = self.rung {
            cfg.rung = rung;
        }
        Ear::new(cfg, Household::default()).map_err(|e| anyhow!("{e}"))
    }

    fn costs(&self, spent: &Spent, whisper_ms: &[u128], audio_s: f64) {
        let mut ms = whisper_ms.to_vec();
        ms.sort_unstable();
        let median = ms.get(ms.len() / 2).copied().unwrap_or(0);
        // The process footprint also holds Metal's own setup; `--whisper-log` gives Whisper's buffers.
        println!(
            "\nCost on this computer, {audio_s:.0} s of audio, CNN on {}:\n  ear with the CNN: {:.1} MB, {:.2}% of one core (the CNN alone {:.2}%)\n  Whisper {} ({}): {} process footprint at load, loaded in {} ms, {median} ms median per segment ({} segments)",
            self.rung.unwrap_or_else(pond_ear::Rung::fastest).name(),
            spent.bytes as f64 / 1e6,
            spent.ns as f64 / 1e9 / audio_s.max(1e-9) * 100.0,
            spent.wake_ns as f64 / 1e9 / audio_s.max(1e-9) * 100.0,
            self.model,
            match self.scan.beam_size {
                Some(_) => "beam search over 30 s",
                None => "greedy over the clip",
            },
            self.whisper_mb
                .map(|m| format!("+{m:.0} MB"))
                .unwrap_or_else(|| "unmeasured".into()),
            self.load_ms,
            ms.len()
        );
    }
}

/// whisper.cpp reports each buffer it allocates through `log`; `--whisper-log` prints them.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{}", r.args());
        }
    }
    fn flush(&self) {}
}

fn main() -> Result<()> {
    if std::env::args().any(|a| a == "--whisper-log") {
        let _ = log::set_logger(&Stderr).map(|()| log::set_max_level(log::LevelFilter::Info));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        bail!(
            "usage: wake_bench record DIR | score DIR|WAV... | listen [--minutes M] [--save WAV]"
        );
    };
    let o = opts(&args[1..])?;
    match cmd.as_str() {
        "record" => {
            let dir = PathBuf::from(o.rest.first().context("record needs a DIR")?);
            record(&o, &dir)?;
            score(&o, &[dir])
        }
        "score" => {
            let inputs: Vec<PathBuf> = o.rest.iter().map(PathBuf::from).collect();
            if inputs.is_empty() && o.talk.is_empty() {
                bail!("score needs a DIR, a WAV or --talk");
            }
            score(&o, &inputs)
        }
        "listen" => listen(&o),
        "derive" => {
            let [src, dst] = &o.rest[..] else {
                bail!("derive needs IN.bin OUT.bin");
            };
            use pond_adapters_whisper::wake_model::{derive, WAKE_AUDIO_CTX, WAKE_TEXT_CTX};
            derive(
                Path::new(src),
                Path::new(dst),
                WAKE_AUDIO_CTX,
                WAKE_TEXT_CTX,
            )
        }
        other => bail!("unknown command {other}"),
    }
}

fn open_mic(o: &Opts) -> Result<pond_audio::MicHandle> {
    let device = match &o.device {
        Some(name) => pond_audio::CpalCapture::with_device(name.clone()),
        None => pond_audio::CpalCapture::new(),
    };
    let (mic, _owner) =
        pond_audio::spawn(Box::new(device), pond_audio::CAPTURE_RATE_HZ, 30_000, true);
    mic.open();
    mic.wait_for(
        |s| !matches!(s, pond_audio::MicState::Closed),
        Duration::from_secs(5),
    );
    match mic.state() {
        pond_audio::MicState::Open => Ok(mic),
        other => bail!("the microphone did not open: {other:?}"),
    }
}

fn record(o: &Opts, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mic = open_mic(o)?;
    let mut index = std::fs::File::create(dir.join("trials.tsv"))?;
    println!(
        "{} trials, about {:.0} minutes. Speak as you would to the pond, from where you sit.\nEach line is said once, when \"now\" appears.",
        TRIALS.len(),
        TRIALS.iter().map(|t| t.seconds + 2.5).sum::<f32>() / 60.0
    );
    std::thread::sleep(Duration::from_secs(3));
    for (i, trial) in TRIALS.iter().enumerate() {
        let how = match trial.how {
            "" => String::new(),
            h => format!("  ({h})"),
        };
        println!("\n[{}/{}]  {}{how}", i + 1, TRIALS.len(), trial.say);
        for n in ["3", "2", "1"] {
            print!("{n} ");
            std::io::stdout().flush()?;
            std::thread::sleep(Duration::from_millis(600));
        }
        // A little before "now", so an early start is not clipped.
        let mut reader = pond_audio::MicReader::starting_back(mic.shared().clone(), RATE / 4);
        println!("now");
        std::thread::sleep(Duration::from_secs_f32(trial.seconds));
        let pcm = reader.drain();
        let loudest = pcm.iter().fold(0f32, |m, v| m.max(v.abs()));
        if loudest < 0.003 {
            println!("  (silent: is the microphone allowed for this terminal in System Settings, Privacy?)");
        }
        let id = format!("{:02}", i + 1);
        std::fs::write(
            dir.join(format!("{id}.wav")),
            pond_ear::wav::encode_wav16(&pcm, RATE as u32),
        )?;
        writeln!(
            index,
            "{id}\t{}\t{}\t{}\t{}",
            trial.label.name(),
            trial.say,
            o.member,
            [trial.how, &o.condition]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    println!("\nRecorded to {}. Scoring...", dir.display());
    Ok(())
}

struct Clip {
    id: String,
    label: Option<Label>,
    say: String,
    member: String,
    condition: String,
    path: PathBuf,
}

fn read_wav(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
    let (rate, pcm) = pond_ear::wav::decode_wav(&bytes).map_err(|e| anyhow!(e))?;
    Ok(match rate as usize {
        RATE => pcm,
        _ => pond_ear::dsp::resample_to_16k(&pcm, rate),
    })
}

fn clips(inputs: &[PathBuf]) -> Result<Vec<Clip>> {
    let mut out = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let index = std::fs::read_to_string(input.join("trials.tsv"))
                .with_context(|| format!("{} has no trials.tsv", input.display()))?;
            for line in index.lines().filter(|l| !l.trim().is_empty()) {
                let f: Vec<&str> = line.split('\t').collect();
                let id = f[0].to_string();
                out.push(Clip {
                    path: input.join(format!("{id}.wav")),
                    label: f.get(1).and_then(|l| Label::parse(l)),
                    say: f.get(2).unwrap_or(&"").to_string(),
                    member: f.get(3).unwrap_or(&"").to_string(),
                    condition: f.get(4).unwrap_or(&"").to_string(),
                    id,
                });
            }
        } else {
            out.push(Clip {
                id: input.display().to_string(),
                label: None,
                say: String::new(),
                member: String::new(),
                condition: String::new(),
                path: input.clone(),
            });
        }
    }
    Ok(out)
}

fn score(o: &Opts, inputs: &[PathBuf]) -> Result<()> {
    let mut clips = clips(inputs)?;
    clips.extend(o.talk.iter().map(|path| {
        Clip {
            id: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            label: Some(Label::Talk),
            say: String::new(),
            member: String::new(),
            condition: String::new(),
            path: path.clone(),
        }
    }));
    // Before anything is scored: hours of it would be lost to a mistyped path.
    for clip in &clips {
        if !clip.path.is_file() {
            bail!("no recording at {}", clip.path.display());
        }
    }
    let bench = Bench::new(o)?;
    let mut rows: Vec<Row> = Vec::new();
    let mut spent = Spent::default();
    let mut audio_s = 0.0;
    let mut whisper_ms = Vec::new();
    println!(
        "\n{:<6} {:<6} {:>6}  {:<8} {:<40} said",
        "clip", "label", "CNN", "Whisper", "Whisper heard"
    );
    for clip in &clips {
        // One at a time: an hour of talk is 230 MB here and as much again in the detectors.
        let pcm = read_wav(&clip.path)?;
        let mut pair = Pair::new(&bench)?;
        // Lead-in quiet: Silero and the CNN need a moment before speech, as in a room.
        pair.push(&vec![0.0; RATE / 2])?;
        pair.push(&pcm)?;
        pair.finish()?;
        let seconds = pcm.len() as f64 / RATE as f64;
        audio_s += seconds;
        // By the same rule as the CNN: the room's ear is listening to the request by then.
        let woke: Vec<(f64, f32)> = pair
            .segs
            .iter()
            .filter(|s| s.whisper)
            .map(|s| (s.start, 1.0))
            .collect();
        let whisper = wakes(&woke, 1.0, WAKE_COOLDOWN_S);
        let cnn = pair.cnn_peak();
        let heard: Vec<&str> = pair.segs.iter().map(|s| s.opening.trim()).collect();
        println!(
            "{:<6} {:<6} {:>6.3}  {:<8} {:<40} {}",
            short(&clip.id, 6),
            clip.label.map(Label::name).unwrap_or("-"),
            cnn,
            if whisper > 0 { "wake" } else { "-" },
            short(&heard.join(" | "), 40),
            clip.say
        );
        if clip.label.is_none() && clips.len() == 1 {
            for s in &pair.segs {
                println!(
                    "    {:>7.2}-{:<7.2} CNN {:.3}  Whisper {}  \"{}\"",
                    s.start,
                    s.end,
                    s.cnn,
                    if s.whisper { "wake" } else { "-" },
                    s.opening.trim()
                );
            }
        }
        whisper_ms.extend(pair.segs.iter().map(|s| s.whisper_ms));
        rows.push(Row {
            label: clip.label,
            member: clip.member.clone(),
            condition: clip.condition.clone(),
            seconds,
            speech_s: pair.segs.iter().map(|s| s.end - s.start).sum(),
            whisper,
            cnn,
            cnn_wakes: wakes(&pair.hops, o.threshold, WAKE_COOLDOWN_S),
        });
        spent.add(&pair);
    }
    summary(&rows, o.threshold);
    let verdict = Verdict::of(&rows, o.threshold);
    verdict.print(o.threshold);
    bench.costs(&spent, &whisper_ms, audio_s);
    if let Some(path) = &o.json {
        let report = report(o, &bench, &rows, &verdict)?;
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)
            .with_context(|| path.display().to_string())?;
        println!("\nWrote {}", path.display());
    }
    Ok(())
}

/// What one detector did on the labelled clips.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
struct Tally {
    /// Wake lines it woke on.
    heard: usize,
    /// Wakes on near lines, ordinary lines and talk.
    near: usize,
    other: usize,
    talk: usize,
}

/// Issue #962's question: is the CNN no worse than Whisper on this household's recordings?
#[derive(Debug, serde::Serialize)]
struct Verdict {
    wake_lines: usize,
    talk_hours: f64,
    /// Of those, the hours in which somebody speaks: a silent recording clears nothing.
    speech_hours: f64,
    whisper: Tally,
    cnn: Tally,
    /// Per member: wake lines, those Whisper heard, those the CNN heard.
    members: std::collections::BTreeMap<String, (usize, usize, usize)>,
    /// `None` while nothing speaks against it but there is too little to clear it by.
    cnn_is_no_worse: Option<bool>,
}

impl Verdict {
    fn of(rows: &[Row], threshold: f32) -> Verdict {
        let (mut whisper, mut cnn) = (Tally::default(), Tally::default());
        let mut members = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
        let (mut wake_lines, mut talk_s, mut speech_s) = (0, 0.0, 0.0);
        for r in rows {
            let (by_whisper, by_cnn) = (r.whisper > 0, r.cnn >= threshold);
            match r.label {
                Some(Wake) => {
                    wake_lines += 1;
                    whisper.heard += usize::from(by_whisper);
                    cnn.heard += usize::from(by_cnn);
                    let m = members.entry(r.member.clone()).or_default();
                    m.0 += 1;
                    m.1 += usize::from(by_whisper);
                    m.2 += usize::from(by_cnn);
                }
                Some(Near) => {
                    whisper.near += r.whisper;
                    cnn.near += r.cnn_wakes;
                }
                Some(Other) => {
                    whisper.other += r.whisper;
                    cnn.other += r.cnn_wakes;
                }
                Some(Label::Talk) => {
                    talk_s += r.seconds;
                    speech_s += r.speech_s;
                    whisper.talk += r.whisper;
                    cnn.talk += r.cnn_wakes;
                }
                None => {}
            }
        }
        // Each member on their own: one voice the CNN misses is a member the room ignores.
        let hears_everyone = members.values().all(|&(_, w, c)| c >= w);
        let false_wakes = |t: &Tally| t.other + t.talk;
        // Near lines apart: Whisper wakes on "Okay goose" by design, which must not make up for
        // the CNN's wakes on talk.
        let no_worse = hears_everyone
            && cnn.near <= whisper.near
            && false_wakes(&cnn) <= false_wakes(&whisper);
        // A member neither detector ever heard is a silent recording, not a tie.
        let enough = speech_s >= ENOUGH_SPEECH_S
            && wake_lines > 0
            && members
                .values()
                .all(|&(said, w, c)| said >= ENOUGH_WAKE_LINES && w + c > 0);
        Verdict {
            wake_lines,
            talk_hours: talk_s / 3600.0,
            speech_hours: speech_s / 3600.0,
            whisper,
            cnn,
            members,
            cnn_is_no_worse: match no_worse {
                false => Some(false),
                true => enough.then_some(true),
            },
        }
    }

    fn print(&self, threshold: f32) {
        if self.wake_lines == 0 && self.talk_hours == 0.0 {
            return;
        }
        println!();
        for (member, (said, whisper, cnn)) in &self.members {
            println!(
                "{}: said it {said} times; Whisper heard {whisper}, the CNN {cnn}",
                match member.as_str() {
                    "" => "Nobody named",
                    name => name,
                }
            );
        }
        println!(
            "Wakes on lines near the phrase: Whisper {}, the CNN {}; on ordinary lines: Whisper {}, the CNN {}",
            self.whisper.near, self.cnn.near, self.whisper.other, self.cnn.other
        );
        if self.talk_hours > 0.0 {
            println!(
                "In {:.2} h without the phrase, {:.2} h of it speech: Whisper woke {} times ({:.2} an hour), the CNN {} ({:.2} an hour)",
                self.talk_hours,
                self.speech_hours,
                self.whisper.talk,
                self.whisper.talk as f64 / self.talk_hours,
                self.cnn.talk,
                self.cnn.talk as f64 / self.talk_hours
            );
        }
        println!(
            "The CNN at {threshold:.2}: {}",
            match self.cnn_is_no_worse {
                Some(true) => "no worse than Whisper on these recordings",
                Some(false) => "WORSE than Whisper on these recordings",
                None =>
                    "not decided; it takes five wake lines a member, some of them heard, and an hour of speech without the phrase (--talk)",
            }
        );
    }
}

fn report(o: &Opts, bench: &Bench, rows: &[Row], verdict: &Verdict) -> Result<serde_json::Value> {
    let clips: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "label": r.label.map(Label::name),
                "member": r.member,
                "condition": r.condition,
                "seconds": r.seconds,
                "speech_seconds": r.speech_s,
                "whisper_wakes": r.whisper,
                "cnn_peak": r.cnn,
                "cnn_wakes": r.cnn_wakes,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "whisper_model": bench.model,
        "wake_model": match &o.wake_model {
            Some(path) => path.display().to_string(),
            None => "embedded hey-goose.onnx".into(),
        },
        "threshold": o.threshold,
        "verdict": serde_json::to_value(verdict)?,
        "clips": clips,
    }))
}

fn short(s: &str, n: usize) -> String {
    match s.chars().count() > n {
        true => format!("{}~", s.chars().take(n - 1).collect::<String>()),
        false => s.to_string(),
    }
}

fn summary(rows: &[Row], threshold: f32) {
    let count = |l: Label| rows.iter().filter(|r| r.label == Some(l)).count();
    let (nw, nn, no) = (count(Wake), count(Near), count(Other));
    if nw + nn + no == 0 {
        let rows: Vec<&Row> = rows.iter().filter(|r| r.label.is_none()).collect();
        if rows.is_empty() {
            return;
        }
        let whisper = rows.iter().filter(|r| r.whisper > 0).count();
        println!(
            "\nUnlabelled: Whisper woke on {whisper} of {} clips.",
            rows.len()
        );
        for th in THRESHOLDS {
            let cnn = rows.iter().filter(|r| r.cnn >= th).count();
            let both = rows.iter().filter(|r| r.whisper > 0 && r.cnn >= th).count();
            println!("  CNN at {th:.2}: {cnn}, both {both}");
        }
        return;
    }
    let hits = |l: Label, f: &dyn Fn(&Row) -> bool| {
        rows.iter().filter(|r| r.label == Some(l) && f(r)).count()
    };
    println!(
        "\n{:<14} {:>14} {:>16} {:>16}",
        "detector",
        format!("wake heard /{nw}"),
        format!("near woke /{nn}"),
        format!("other woke /{no}")
    );
    let line = |name: String, f: &dyn Fn(&Row) -> bool| {
        println!(
            "{:<14} {:>14} {:>16} {:>16}",
            name,
            hits(Wake, f),
            hits(Near, f),
            hits(Other, f)
        )
    };
    line("Whisper".into(), &|r| r.whisper > 0);
    for th in THRESHOLDS {
        line(format!("CNN at {th:.2}"), &|r| r.cnn >= th);
    }
    let mut wake: Vec<f32> = rows
        .iter()
        .filter(|r| r.label == Some(Wake))
        .map(|r| r.cnn)
        .collect();
    wake.sort_by(|a, b| a.total_cmp(b));
    let other_max = rows
        .iter()
        .filter(|r| r.label == Some(Other))
        .map(|r| r.cnn)
        .fold(0.0, f32::max);
    let near_max = rows
        .iter()
        .filter(|r| r.label == Some(Near))
        .map(|r| r.cnn)
        .fold(0.0, f32::max);
    let whisper_only = hits(Wake, &|r| r.whisper > 0 && r.cnn < threshold);
    let cnn_only = hits(Wake, &|r| r.whisper == 0 && r.cnn >= threshold);
    println!(
        "\nCNN scores on the wake lines, lowest first: {}",
        wake.iter()
            .map(|p| format!("{p:.3}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "Highest CNN score on an ordinary line {other_max:.3}, on a near line {near_max:.3}.\nAt {threshold:.2}: Whisper heard {whisper_only} wake lines the CNN missed; the CNN heard {cnn_only} Whisper missed."
    );
}

fn listen(o: &Opts) -> Result<()> {
    let bench = Bench::new(o)?;
    let mic = open_mic(o)?;
    let mut reader = pond_audio::MicReader::new(mic.shared().clone());
    let mut pair = Pair::new(&bench)?;
    let mut saved: Vec<f32> = Vec::new();
    let started = Instant::now();
    let limit = o.minutes.map(|m| Duration::from_secs_f64(m * 60.0));
    println!(
        "Listening{}. Each stretch of speech prints the CNN's score and what Whisper heard. Ctrl-C ends it.",
        limit
            .map(|l| format!(" for {:.0} min", l.as_secs_f64() / 60.0))
            .unwrap_or_default()
    );
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc_flag(stop);
    }
    let mut shown = 0;
    while !stop.load(std::sync::atomic::Ordering::Relaxed)
        && limit.is_none_or(|l| started.elapsed() < l)
    {
        std::thread::sleep(Duration::from_millis(100));
        let pcm = reader.drain();
        if o.save.is_some() {
            saved.extend_from_slice(&pcm);
        }
        pair.push(&pcm)?;
        for s in &pair.segs[shown..] {
            println!(
                "{:>7.1}s  {:>4.1}s  CNN {:.3} {:<5} Whisper {:<5} \"{}\"",
                s.start,
                s.end - s.start,
                s.cnn,
                if s.cnn >= o.threshold { "wake" } else { "-" },
                if s.whisper { "wake" } else { "-" },
                s.opening.trim()
            );
        }
        shown = pair.segs.len();
    }
    let audio_s = started.elapsed().as_secs_f64();
    let whisper = pair.segs.iter().filter(|s| s.whisper).count();
    println!("\n{} segments; Whisper woke on {whisper}.", pair.segs.len());
    for th in THRESHOLDS {
        let cnn = pair.segs.iter().filter(|s| s.cnn >= th).count();
        let both = pair
            .segs
            .iter()
            .filter(|s| s.whisper && s.cnn >= th)
            .count();
        println!("  CNN at {th:.2}: {cnn} (both {both})");
    }
    let ms: Vec<u128> = pair.segs.iter().map(|s| s.whisper_ms).collect();
    let mut spent = Spent::default();
    spent.add(&pair);
    bench.costs(&spent, &ms, audio_s);
    if let Some(path) = &o.save {
        std::fs::write(path, pond_ear::wav::encode_wav16(&saved, RATE as u32))?;
        println!("Saved the audio to {}", path.display());
    }
    Ok(())
}

/// Ctrl-C ends `listen` with its summary instead of killing it; no handler crate for one example.
fn ctrlc_flag(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::spawn(move || {
        rt.block_on(async {
            if tokio::signal::ctrl_c().await.is_ok() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: Label, member: &str, whisper: usize, cnn: f32, seconds: f64) -> Row {
        Row {
            label: Some(label),
            member: member.into(),
            condition: String::new(),
            seconds,
            speech_s: seconds,
            whisper,
            cnn,
            cnn_wakes: usize::from(cnn >= 0.97),
        }
    }

    #[test]
    fn a_phrase_scored_on_several_hops_is_one_wake() {
        let hops = [
            (1.0, 0.98),
            (1.08, 0.99),
            (1.16, 0.4),
            (2.9, 0.99),
            (3.0, 0.99),
        ];
        assert_eq!(wakes(&hops, 0.97, 2.0), 2);
        assert_eq!(wakes(&hops, 0.999, 2.0), 0);
    }

    fn said(member: &str, times: usize, whisper: usize, cnn: f32) -> Vec<Row> {
        (0..times)
            .map(|_| row(Wake, member, whisper, cnn, 4.0))
            .collect()
    }

    fn judged(rows: &[Row]) -> Option<bool> {
        Verdict::of(rows, 0.97).cnn_is_no_worse
    }

    #[test]
    fn a_detector_that_misses_one_member_is_worse_however_well_it_hears_the_rest() {
        let talk = row(Label::Talk, "", 3, 0.5, 7200.0);
        let mut rows = said("Amina", 5, 0, 0.99);
        rows.extend(said("Zawadi", 5, 1, 0.5));
        rows.push(talk);
        let verdict = Verdict::of(&rows, 0.97);
        assert_eq!((verdict.whisper.heard, verdict.cnn.heard), (5, 5));
        assert_eq!((verdict.talk_hours, verdict.whisper.talk), (2.0, 3));
        assert_eq!(verdict.cnn_is_no_worse, Some(false));
        rows[5..10].iter_mut().for_each(|r| r.cnn = 0.98);
        assert_eq!(judged(&rows), Some(true));
        rows[10].cnn_wakes = 4;
        assert_eq!(judged(&rows), Some(false));
    }

    #[test]
    fn wakes_on_near_lines_count_on_their_own() {
        let mut rows = said("Amina", 5, 1, 0.99);
        // Whisper's false wakes on talk do not buy the CNN any on rhymes.
        rows.push(row(Label::Talk, "", 3, 0.5, 3600.0));
        rows.push(row(Near, "", 0, 0.5, 4.0));
        assert_eq!(judged(&rows), Some(true));
        rows[6].cnn_wakes = 1;
        assert_eq!(judged(&rows), Some(false));
    }

    #[test]
    fn too_little_to_judge_by_can_condemn_the_cnn_but_never_clear_it() {
        assert_eq!(judged(&said("Amina", 5, 1, 0.99)), None, "no talk");
        let mut rows = said("Amina", 5, 1, 0.99);
        rows.push(row(Label::Talk, "", 0, 0.1, 60.0));
        assert_eq!(judged(&rows), None, "a minute of talk");
        rows[5].cnn_wakes = 1;
        assert_eq!(judged(&rows), Some(false));
        let mut rows = said("Amina", 4, 1, 0.99);
        rows.push(row(Label::Talk, "", 0, 0.1, 3600.0));
        assert_eq!(judged(&rows), None, "four lines");
        assert_eq!(judged(&rows[4..]), None, "talk alone");
    }

    #[test]
    fn a_recording_of_silence_clears_nothing() {
        let mut rows = said("Amina", 5, 1, 0.99);
        rows.push(row(Label::Talk, "", 0, 0.0, 7200.0));
        assert_eq!(judged(&rows), Some(true));
        rows[5].speech_s = 60.0;
        assert_eq!(judged(&rows), None, "two hours of an idle room");
        rows[5].speech_s = 3600.0;
        rows.extend(said("Zawadi", 5, 0, 0.0));
        assert_eq!(judged(&rows), None, "neither detector ever heard Zawadi");
    }
}
