//! When an utterance has ended: one rule on Silero's probabilities in place of the pond's four
//! energy gates, kept apart from the models so it can be tested on any probability stream.

use super::front::RATE;
use crate::engine::silero::CHUNK;

/// Silero's own hysteresis (speech at >= 0.5, over below 0.35, as the official
/// `get_speech_timestamps`), then a quiet stretch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Endpoint {
    pub on: f32,
    pub off: f32,
    /// Quiet after the last speech that ends the utterance.
    pub end_silence_ms: u32,
    /// After a wake, how long to wait for the command to start.
    pub command_timeout_ms: u32,
    /// Longest utterance.
    pub max_ms: u32,
    /// Longest segment for the host's wake detector, which reads only a segment's opening: speech
    /// that never pauses (a television, a room of talk) is cut this often.
    pub segment_max_ms: u32,
    pub adaptive: bool,
}

impl Endpoint {
    pub fn adaptive() -> Self {
        Self {
            adaptive: true,
            ..Self::default()
        }
    }
}

impl Default for Endpoint {
    fn default() -> Self {
        Endpoint {
            on: 0.5,
            off: 0.35,
            end_silence_ms: 800,
            command_timeout_ms: 5_000,
            max_ms: 30_000,
            segment_max_ms: SEGMENT_MAX_MS,
            adaptive: false,
        }
    }
}

/// Speech this far past the wake segment without a pause is the command said in one breath
/// ("hey goose what time is it").
pub const RUN_ON_MS: usize = 300;
/// About what a wake phrase takes to say, taken off speech nobody can place the phrase in.
pub const WAKE_PHRASE_MS: usize = 1_000;
/// The official 30 ms speech pad after the last voiced chunk.
pub const SPEECH_PAD_MS: usize = 30;
/// The longest sound of the pond's own that is left out of the request, a little over the wake
/// ping. An announcement lasts longer: somebody talking over one still means what they say.
const PING_MS: usize = 400;
/// Playback this close to the end of the last chunk continues it.
const PLAY_GAP_MS: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `start..end` (absolute samples) is the whole utterance, wake phrase included. `voiced` is
    /// how many samples of speech the request itself holds: neither the wake phrase's end nor what
    /// was heard over a ping the pond played during the turn counts.
    Utterance {
        start: usize,
        end: usize,
        voiced: usize,
    },
    /// A wake, then no command.
    Silence,
}

/// What one voice-activity step changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// Speech turned on (`Some(true)`) or off.
    pub speech: Option<bool>,
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Copy, Debug)]
struct Turn {
    start: usize,
    wake_end: usize,
    /// Voice activity has gone quiet since the wake: the phrase itself is over.
    wake_done: bool,
    heard_command: bool,
    last_voice: usize,
    voiced: usize,
    /// What the pond began to play during the turn, as the wake ping: its echo is not the person.
    played: Option<(usize, usize)>,
}

impl Turn {
    fn over_playback(&self, end: usize) -> bool {
        self.played.is_some_and(|(from, to)| {
            let to = to.min(from + RATE * PING_MS / 1000);
            end > from && end.saturating_sub(CHUNK) < to
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Endpointer {
    pub cfg: Endpoint,
    speaking: bool,
    turn: Option<Turn>,
    noise_floor: f32,
    /// Where the latest playback ends on the microphone's clock.
    played_to: usize,
}

impl Endpointer {
    pub fn new(cfg: Endpoint) -> Endpointer {
        Endpointer {
            cfg,
            speaking: false,
            turn: None,
            noise_floor: 0.03,
            played_to: 0,
        }
    }

    pub fn reset(&mut self) {
        self.speaking = false;
        self.turn = None;
        self.noise_floor = 0.03;
        self.played_to = 0;
    }

    pub fn speaking(&self) -> bool {
        self.speaking
    }

    pub fn listening(&self) -> bool {
        self.turn.is_some()
    }

    /// A wake (or a second one) starts a fresh utterance from the wake segment.
    pub fn wake(&mut self, start: usize, wake_end: usize) {
        self.turn = Some(Turn {
            start,
            wake_end,
            wake_done: false,
            heard_command: false,
            last_voice: wake_end,
            voiced: 0,
            played: None,
        });
    }

    /// The wake phrase said again, ending at `wake_end`, before its request was over: the phrase
    /// is no request, so its speech is taken back off and the wait starts over.
    pub fn wake_again(&mut self, wake_end: usize) {
        let Some(turn) = self.turn.as_mut().filter(|t| wake_end > t.wake_end) else {
            return;
        };
        turn.voiced = turn.voiced.saturating_sub(RATE * WAKE_PHRASE_MS / 1000);
        turn.heard_command = turn.voiced > 0;
        turn.wake_end = wake_end;
        turn.wake_done = false;
    }

    /// Listen from `start` with no wake phrase to wait out: push-to-talk, or after a barge-in.
    pub fn listen(&mut self, start: usize) {
        self.listen_on(start, start, 0);
    }

    /// Go on with an utterance that began at `start` and already holds `voiced` samples of speech
    /// (0 when nothing has been asked yet): the wait for more counts from `from`.
    pub fn listen_on(&mut self, start: usize, from: usize, voiced: usize) {
        self.turn = Some(Turn {
            start,
            wake_end: from,
            wake_done: true,
            heard_command: voiced > 0,
            last_voice: from,
            voiced,
            played: None,
        });
    }

    /// The pond plays absolute samples `start..end`, told before the voice activity over them.
    /// Sound already playing when the turn began, as music does, is not held against the person.
    pub fn playing(&mut self, start: usize, end: usize) {
        let began = start > self.played_to + RATE * PLAY_GAP_MS / 1000;
        self.played_to = self.played_to.max(end);
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        match turn.played.as_mut() {
            Some(played) if !began => played.1 = played.1.max(end),
            _ if began => turn.played = Some((start, end)),
            _ => {}
        }
    }

    pub fn cancel(&mut self) {
        self.turn = None;
    }

    /// One Silero chunk ending at absolute sample `end` with speech probability `p`.
    pub fn vad(&mut self, end: usize, p: f32) -> Step {
        let (thresh_on, thresh_off) = if self.cfg.adaptive {
            if !self.speaking && p < 0.35 {
                const ALPHA: f32 = 0.02;
                self.noise_floor = self.noise_floor * (1.0 - ALPHA) + p * ALPHA;
            }
            let dynamic_on = (self.noise_floor + 0.25).clamp(0.28, self.cfg.on);
            let dynamic_off = (dynamic_on - 0.12).clamp(0.18, self.cfg.off);
            if self.turn.is_some() {
                (
                    (dynamic_on - 0.04).clamp(0.24, self.cfg.on),
                    (dynamic_off - 0.04).clamp(0.16, self.cfg.off),
                )
            } else {
                (dynamic_on, dynamic_off)
            }
        } else {
            (self.cfg.on, self.cfg.off)
        };

        let was = self.speaking;
        self.speaking = if was { p >= thresh_off } else { p >= thresh_on };
        let mut step = Step {
            speech: (self.speaking != was).then_some(self.speaking),
            outcome: None,
        };
        let Some(turn) = self.turn.as_mut() else {
            return step;
        };
        // A listen can be asked to begin a little ahead, once the pond's last sound has died away.
        if turn.wake_done && end <= turn.wake_end {
            return step;
        }
        let ms = |samples: usize| (samples as u64 * 1000 / RATE as u64) as u32;
        // The command is speech after the wake phrase has finished, or speech that runs on past
        // it; a pause between the two is normal.
        if self.speaking {
            turn.last_voice = end;
            if turn.wake_done || end > turn.wake_end + RATE * RUN_ON_MS / 1000 {
                turn.heard_command = true;
                if !turn.over_playback(end) {
                    turn.voiced += CHUNK;
                }
            }
        } else {
            turn.wake_done = true;
        }
        let turn = *turn;
        let ep = self.cfg;
        if turn.heard_command && !self.speaking && ms(end - turn.last_voice) >= ep.end_silence_ms
            || ms(end - turn.start) >= ep.max_ms
        {
            let pad = RATE * SPEECH_PAD_MS / 1000;
            step.outcome = Some(Outcome::Utterance {
                start: turn.start,
                end: (turn.last_voice + pad).min(end),
                voiced: turn.voiced,
            });
            self.turn = None;
        } else if !turn.heard_command
            && !self.speaking
            && ms(end.saturating_sub(turn.wake_end)) >= ep.command_timeout_ms
        {
            step.outcome = Some(Outcome::Silence);
            self.turn = None;
        }
        step
    }
}

/// Silero turns on after a word has begun; a host transcribing the segment needs its first consonant.
pub const SEGMENT_PRE_ROLL_MS: usize = 200;
/// From the nano's room bench: in babble a 30 s segment hid a wake past its scanned opening; 8 s
/// caught 58 of 60 wakes at +10 dB where 30 s caught 47.
pub const SEGMENT_MAX_MS: u32 = 8_000;
/// Less voiced time than this is a click or a cough, and Whisper invents words for it (the official
/// `min_speech_duration_ms`).
pub const SEGMENT_MIN_SPEECH_MS: usize = 250;

/// A finished stretch of speech outside a turn, in absolute samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: usize,
    pub end: usize,
    /// How many of its samples are speech.
    pub voiced: usize,
    /// The segment cap ended it with speech going on.
    pub cut: bool,
}

#[derive(Clone, Copy, Debug)]
struct Open {
    start: usize,
    last_voice: usize,
    voiced: usize,
}

/// Each stretch of speech outside a turn, for a wake detector that reads a segment's opening: it ends
/// after the endpoint's quiet stretch, or is cut at the segment cap with speech still going.
#[derive(Clone, Debug, Default)]
pub struct Segmenter {
    open: Option<Open>,
    last_end: usize,
}

impl Segmenter {
    pub fn reset(&mut self) {
        self.open = None;
        self.last_end = 0;
    }

    /// Drop a segment in progress: its audio belongs to a turn now.
    pub fn cancel(&mut self) {
        self.open = None;
    }

    /// A voice-activity step ending at `end` that a turn took instead.
    pub fn skip(&mut self, end: usize) {
        self.open = None;
        self.last_end = end;
    }

    /// One voice-activity step ending at absolute sample `end`, `speaking` after the endpointer's
    /// hysteresis; returns a segment once it has finished.
    pub fn step(&mut self, cfg: &Endpoint, end: usize, speaking: bool) -> Option<Segment> {
        let chunk = end.saturating_sub(self.last_end);
        self.last_end = end;
        let ms = |samples: usize| samples * 1000 / RATE;
        if speaking {
            let open = self.open.get_or_insert(Open {
                start: end.saturating_sub(chunk + RATE * SEGMENT_PRE_ROLL_MS / 1000),
                last_voice: end,
                voiced: 0,
            });
            open.last_voice = end;
            open.voiced += chunk;
        }
        let open = self.open?;
        let quiet = !speaking && ms(end - open.last_voice) >= cfg.end_silence_ms as usize;
        let too_long = ms(end - open.start) >= cfg.segment_max_ms.min(cfg.max_ms) as usize;
        if !quiet && !too_long {
            return None;
        }
        self.open = None;
        if speaking {
            // Cut at the longest utterance; the speech still going on opens the next segment.
            self.open = Some(Open {
                start: end,
                last_voice: end,
                voiced: 0,
            });
        }
        if ms(open.voiced) < SEGMENT_MIN_SPEECH_MS {
            return None;
        }
        let pad = RATE * SPEECH_PAD_MS / 1000;
        Some(Segment {
            start: open.start,
            end: (open.last_voice + pad).min(end),
            voiced: open.voiced,
            cut: !quiet,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK: usize = 512;

    /// Feeds `(probability, chunks)` runs from absolute sample `at`; returns each outcome with the
    /// chunk end it fired on.
    fn run(e: &mut Endpointer, at: &mut usize, runs: &[(f32, usize)]) -> Vec<(usize, Outcome)> {
        let mut out = Vec::new();
        for &(p, n) in runs {
            for _ in 0..n {
                *at += CHUNK;
                if let Some(o) = e.vad(*at, p).outcome {
                    out.push((*at, o));
                }
            }
        }
        out
    }

    #[test]
    fn a_wake_a_pause_and_a_command_end_800_ms_after_the_last_speech() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        // The tail of the wake phrase, a pause, two seconds of command, then quiet.
        let out = run(
            &mut e,
            &mut at,
            &[(0.9, 3), (0.1, 15), (0.9, 62), (0.1, 40)],
        );
        let last_voice = 16_000 + 80 * CHUNK;
        assert_eq!(out.len(), 1, "{out:?}");
        let (fired, Outcome::Utterance { start, end, .. }) = out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(start, 8_000);
        assert_eq!(end, last_voice + 480);
        let quiet_ms = (fired - last_voice) * 1000 / 16_000;
        assert!(
            (800..800 + 32).contains(&quiet_ms),
            "fired after {quiet_ms} ms of quiet"
        );
        assert!(!e.listening());
    }

    #[test]
    fn a_pause_inside_the_wake_phrase_is_not_the_end() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        // No command yet: a second of quiet right after the wake does not end the utterance.
        let out = run(&mut e, &mut at, &[(0.1, 31)]);
        assert!(out.is_empty() && e.listening());
    }

    #[test]
    fn hysteresis_holds_speech_between_off_and_on() {
        let mut e = Endpointer::new(Endpoint::default());
        assert_eq!(e.vad(512, 0.45).speech, None);
        assert_eq!(e.vad(1024, 0.55).speech, Some(true));
        assert_eq!(e.vad(1536, 0.36).speech, None);
        assert_eq!(e.vad(2048, 0.34).speech, Some(false));
    }

    #[test]
    fn a_wake_with_nothing_after_it_times_out_as_silence() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        let out = run(&mut e, &mut at, &[(0.1, 200)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, Outcome::Silence);
        let waited = (out[0].0 - 16_000) * 1000 / 16_000;
        assert!((5_000..5_032).contains(&waited), "{waited} ms");
    }

    #[test]
    fn a_command_in_one_breath_counts_after_the_run_on() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        let out = run(&mut e, &mut at, &[(0.9, 40), (0.1, 30)]);
        assert!(
            matches!(out.as_slice(), [(_, Outcome::Utterance { .. })]),
            "{out:?}"
        );
    }

    #[test]
    fn endless_speech_is_cut_at_the_longest_utterance() {
        let mut e = Endpointer::new(Endpoint {
            max_ms: 3_000,
            ..Endpoint::default()
        });
        let mut at = 0;
        e.listen(0);
        let out = run(&mut e, &mut at, &[(0.9, 200)]);
        let (fired, Outcome::Utterance { end, .. }) = out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(fired * 1000 / 16_000, 3_008);
        assert_eq!(end, fired);
    }

    /// Feeds `(probability, chunks)` runs through an endpointer's hysteresis into a segmenter.
    fn segments(cfg: Endpoint, runs: &[(f32, usize)]) -> Vec<(usize, usize, usize)> {
        let mut e = Endpointer::new(cfg);
        let mut s = Segmenter::default();
        let (mut at, mut out) = (0, Vec::new());
        for &(p, n) in runs {
            for _ in 0..n {
                at += CHUNK;
                e.vad(at, p);
                if let Some(seg) = s.step(&cfg, at, e.speaking()) {
                    out.push((at, seg.start, seg.end));
                }
            }
        }
        out
    }

    #[test]
    fn a_segment_reaches_back_before_the_onset_and_ends_after_the_quiet() {
        let out = segments(Endpoint::default(), &[(0.1, 20), (0.9, 40), (0.1, 40)]);
        let [(fired, start, end)] = out[..] else {
            panic!("{out:?}")
        };
        let onset = 21 * CHUNK;
        assert_eq!(start, onset - CHUNK - 16_000 * SEGMENT_PRE_ROLL_MS / 1000);
        let last_voice = 60 * CHUNK;
        assert_eq!(end, last_voice + 480);
        let quiet_ms = (fired - last_voice) * 1000 / 16_000;
        assert!((800..832).contains(&quiet_ms), "{quiet_ms} ms");
    }

    #[test]
    fn a_pause_shorter_than_the_quiet_stretch_stays_inside_one_segment() {
        let out = segments(
            Endpoint::default(),
            &[(0.9, 20), (0.1, 20), (0.9, 20), (0.1, 40)],
        );
        assert_eq!(out.len(), 1, "{out:?}");
    }

    #[test]
    fn a_click_is_not_a_segment() {
        let out = segments(Endpoint::default(), &[(0.1, 5), (0.9, 2), (0.1, 60)]);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn endless_speech_is_cut_into_segments_of_the_segment_cap() {
        let cfg = Endpoint {
            segment_max_ms: 3_000,
            ..Endpoint::default()
        };
        let out = segments(cfg, &[(0.9, 200), (0.1, 40)]);
        assert!(out.len() >= 2, "{out:?}");
        let (fired, start, _) = out[0];
        assert!((fired - start) * 1000 / 16_000 >= 3_000);
        assert_eq!(
            out[1].1, fired,
            "the next segment starts where the cut fell"
        );
    }

    #[test]
    fn only_a_segment_the_cap_cut_says_so() {
        let cfg = Endpoint {
            segment_max_ms: 3_000,
            ..Endpoint::default()
        };
        let mut e = Endpointer::new(cfg);
        let mut s = Segmenter::default();
        let (mut at, mut cuts) = (0, Vec::new());
        for &(p, n) in &[(0.9f32, 120usize), (0.1, 40), (0.9, 20), (0.1, 40)] {
            for _ in 0..n {
                at += CHUNK;
                e.vad(at, p);
                if let Some(seg) = s.step(&cfg, at, e.speaking()) {
                    cuts.push(seg.cut);
                }
            }
        }
        assert_eq!(
            cuts,
            [true, false, false],
            "a cut, its quiet ending, a short one"
        );
    }

    #[test]
    fn listening_without_a_wake_takes_the_first_speech_as_the_command() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 0;
        e.listen(0);
        let out = run(&mut e, &mut at, &[(0.1, 5), (0.9, 10), (0.1, 30)]);
        let [(_, Outcome::Utterance { start: 0, end, .. })] = out.as_slice() else {
            panic!("{out:?}")
        };
        assert_eq!(*end, 15 * CHUNK + 480);
    }

    fn voiced_of(out: &[(usize, Outcome)]) -> usize {
        match out {
            [(_, Outcome::Utterance { voiced, .. })] => *voiced,
            other => panic!("not one utterance: {other:?}"),
        }
    }

    #[test]
    fn only_speech_after_the_wake_phrase_counts_as_the_request() {
        // The phrase's end, then quiet: a blip after it is all the request there is.
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        let out = run(&mut e, &mut at, &[(0.9, 5), (0.1, 6), (0.9, 2), (0.1, 30)]);
        assert_eq!(voiced_of(&out), 2 * CHUNK);

        // One breath: what runs on past the phrase by RUN_ON_MS.
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        let out = run(&mut e, &mut at, &[(0.9, 40), (0.1, 30)]);
        assert_eq!(voiced_of(&out), 31 * CHUNK);
    }

    /// "Hey goose... hey goose", half a second apart, then `after`.
    fn said_twice(after: &[(f32, usize)]) -> Vec<(usize, Outcome)> {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        assert!(run(&mut e, &mut at, &[(0.1, 15), (0.9, 19), (0.1, 2)]).is_empty());
        e.wake_again(at - CHUNK);
        run(&mut e, &mut at, after)
    }

    #[test]
    fn the_wake_phrase_said_twice_is_no_request() {
        let out = said_twice(&[(0.1, 200)]);
        assert!(matches!(out[..], [(_, Outcome::Silence)]), "{out:?}");

        let out = said_twice(&[(0.1, 60), (0.9, 20), (0.1, 30)]);
        assert_eq!(voiced_of(&out), 20 * CHUNK, "only the request counts");
    }

    #[test]
    fn a_request_already_said_outlives_the_wake_phrase_after_it() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        run(&mut e, &mut at, &[(0.1, 2), (0.9, 50)]);
        e.wake_again(at);
        let out = run(&mut e, &mut at, &[(0.1, 30)]);
        assert_eq!(voiced_of(&out), 50 * CHUNK - RATE * WAKE_PHRASE_MS / 1000);
    }

    #[test]
    fn the_pings_echo_is_not_the_person_but_music_already_playing_is_no_bar() {
        let request = [(0.1, 2), (0.9, 20), (0.1, 30)];
        let ping = |e: &mut Endpointer| e.playing(16_000 + 4 * CHUNK, 16_000 + 9 * CHUNK);

        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        ping(&mut e);
        assert_eq!(voiced_of(&run(&mut e, &mut at, &request)), 15 * CHUNK);

        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.playing(0, 16_000 + 4 * CHUNK);
        e.wake(8_000, at);
        ping(&mut e);
        assert_eq!(voiced_of(&run(&mut e, &mut at, &request)), 20 * CHUNK);
    }

    #[test]
    fn a_request_spoken_over_an_announcement_still_counts() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.wake(8_000, at);
        // It begins with the request and outlasts it, told a chunk at a time as playback is.
        for chunk in 2..60 {
            e.playing(at + chunk * CHUNK, at + (chunk + 1) * CHUNK);
        }
        let out = run(&mut e, &mut at, &[(0.1, 2), (0.9, 40), (0.1, 30)]);
        let left_out = (RATE * PING_MS / 1000).div_ceil(CHUNK);
        assert_eq!(voiced_of(&out), (40 - left_out) * CHUNK);
    }

    #[test]
    fn listening_on_keeps_the_start_and_waits_from_now() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 64_000;
        e.listen_on(8_000, at, 0);
        // Four seconds of quiet, though the wake is seven back by then.
        let out = run(&mut e, &mut at, &[(0.1, 125), (0.9, 10), (0.1, 30)]);
        let [(_, Outcome::Utterance { start, voiced, .. })] = out[..] else {
            panic!("{out:?}")
        };
        assert_eq!((start, voiced), (8_000, 10 * CHUNK));

        let mut at = 64_000;
        e.listen_on(8_000, at, 0);
        let out = run(&mut e, &mut at, &[(0.1, 200)]);
        assert!(matches!(out[..], [(_, Outcome::Silence)]), "{out:?}");
    }

    #[test]
    fn a_request_already_heard_ends_on_quiet_with_nothing_more_said() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 64_000;
        e.listen_on(8_000, at, 5 * CHUNK);
        assert_eq!(
            voiced_of(&run(&mut e, &mut at, &[(0.1, 40)])),
            5 * CHUNK,
            "the wake's cut segment held the request"
        );
    }

    #[test]
    fn a_listen_asked_to_begin_ahead_hears_nothing_before_it() {
        let mut e = Endpointer::new(Endpoint::default());
        let mut at = 16_000;
        e.listen(at + 6 * CHUNK);
        let out = run(
            &mut e,
            &mut at,
            &[(0.9, 4), (0.1, 60), (0.9, 10), (0.1, 30)],
        );
        assert_eq!(
            voiced_of(&out),
            10 * CHUNK,
            "the reply's tail is not speech"
        );
    }

    #[test]
    fn adaptive_vad_tracks_ambient_noise_and_detects_quiet_far_field_speech() {
        let mut e = Endpointer::new(Endpoint::adaptive());
        let mut at = 0;
        for _ in 0..30 {
            at += CHUNK;
            assert_eq!(e.vad(at, 0.02).speech, None);
        }
        at += CHUNK;
        assert_eq!(e.vad(at, 0.32).speech, Some(true));
        assert!(e.speaking());
    }
}
