# Voice pipeline efficiency

What keeps the voice loop quick to answer and bounded in memory, and where each lever lives. The
loop itself, and the detector's knobs and live values, are in [Voice mode](developer/voice-mode.md).

## From wake word to request

| Lever | What it saves | Where |
|---|---|---|
| Energy gate | Windows quieter than `voice_kws_energy_threshold` (0.003) never reach Whisper, so a quiet room costs almost nothing | `detection_loop`, `crates/pond-adapters-whisper/src/lib.rs` |
| Cheap wake decode | `TranscribeOpts::wake_word()`: greedy, 2 threads (so detection cannot starve the request decode of cores), audio context fitted to the 1.4 s clip instead of Whisper's full 30 s | `crates/pond-adapters-whisper/src/in_process.rs` |
| One breath | The capture reaches back `lookback_ms` (900) past the trigger, so "Goose, what's the weather" is one utterance and needs no second recording | `WhisperKeywordDetector` |
| Silence ends captures | 400 ms under RMS 0.0025 ends the post-trigger capture (`voice_kws_post_trigger_silence_ms`); recording then continues until 800 ms of non-speech as judged by Silero, so a pause after the wake word does not cut the request | `detection_loop`, `record_mono_f32_until_silence` |
| Speculative reply | On follow-up turns a transcription starts at the first silent frame and a reply starts from it before the 800 ms confirm; resumed speech or a different final transcript discards it | `record_mono_f32_vad`, `ChatService::listen_with_speculative_chat` |
| Prefix prewarm | With a `local`/`gguf` provider, model load and system-prompt prefill happen before `ready`, not on the first request | `run_chat` (`warm_agent.prewarm`), `crates/pond-server/src/main.rs` |
| Working tone, no filler | The wait is covered by a tone that stops at the first speech unit, not by speech that would have to finish first | `WorkingTone` in `chat.rs`, `start_thinking_tone_thread` in `crates/pond-audio-out` |

## From first token to first sound

| Lever | Detail | Where |
|---|---|---|
| Whole replies | `ReplySplitter` hands Kokoro a reply whole, so Kokoro shapes its pauses; only a reply past one pass (200 tokens, about 11 s of speech) is cut, at the last sentence end that fits ([TTS text normalization](tts-text-normalization.md)) | `crates/pond-voice/src/text.rs` |
| Pipelined synthesis | `SpeechPipeline`: one task synthesizes units, another plays them, so unit N+1 synthesizes while N plays. It measures each unit, and holds a sound that starts from silence until the units still owed can follow it without a gap | `crates/pond-core/src/models/services/voice/speech_pipeline.rs`, used by `stream_response_inner` and `crates/pond-audio-out/src/bus.rs` |
| Kokoro session | Loaded once, on first synthesis (in `chat`, the startup greeting), with ONNX Runtime graph optimization at level 3. The optimized graph is saved beside the model as `<stem>.cache.onnx` and reused while it is newer than the model, so later loads skip optimization | `Engine::load`, `crates/pond-adapters-kokoro/src/engine.rs` |
| Long speech on the GPU | On a Jetson with the GPU runtime, a unit of 100 tokens or more that more speech follows is made by a helper process on CUDA, about ten times faster; short replies stay on the CPU ([below](#long-speech-on-the-gpu)) | `crates/pond-adapters-kokoro/src/gpu.rs`, `kokoro_gpu_speech` in `crates/pond-server/src/main.rs` |
| ORT threads | Intra-op threads = cores minus 2, clamped to 2..6, so speech beats real time without starving the LLM | `default_intra_threads`, `crates/pond-adapters-kokoro/src/lib.rs` |
| Quality tier | The host default is `q8f16`, and `q4f16` on aarch64 Linux, where `q8f16` produces silence and `q8` runs slower than real time; `usable_quality` swaps an unusable tier before loading | `host_default_quality`, `usable_quality` |
| Unload and prewarm | `serve` can drop the Kokoro session to free memory and reload it ahead of need: `POST /api/v1/voice/tts/unload`, `/voice/tts/prewarm`, `GET /voice/tts/status` | `crates/pond-api/src/routes.rs`, `crates/pond-server/src/kokoro_control.rs` |
| One output stream | The speaker is held open across utterances (`Speaker`) and reopened only when the route changes; reopening per sentence degrades CoreAudio over turns | `crates/pond-audio-out/src/lib.rs` |
| DAC wake pre-roll | When nothing has played for 500 ms, 300 ms of silence is played first, so a USB DAC ramping up from idle does not clip the first syllable. Only the first audio after idle gets it: a unit of the same reply after a slow synthesis plays at once | `needs_wake_preroll`, `play` in `crates/pond-audio-out/src/lib.rs` |
| Kokoro's memory | No ORT arena (ort's CPU default; the session also says so) and no memory patterns. Resident memory still rises to the peak of the longest forward pass and stays there: on the Mac, 577 MB after load to 1,062 MB with units under the 200-token budget, 868 MB with units under 120 tokens | `Engine::load_session`, `crates/pond-adapters-kokoro/src/engine.rs`; the ignored `resident_memory_over_fifty_units` test |

## Long speech on the GPU

Kokoro on the CPU takes a little longer to make speech than the speech lasts, so a briefing of
eight units is two minutes of synthesis. On a Jetson with the GPU runtime installed
(`giap.sh onnxruntime install`, which `giap.sh install` runs), long speech goes to the GPU instead.

- **What goes there.** A unit of `GPU_FROM_TOKENS` (100) phoneme tokens or more that is not the
  last of its speech starts the helper, and every later unit of that speech follows it, the last
  one included. A reply of one unit, and a short line before a tool call, stay on the CPU: the
  helper takes longer to start than the CPU takes to say them.
- **Why a helper process.** ONNX Runtime's CUDA provider keeps its memory when a session is
  dropped and returns it only when its process exits. Measured on the Orin Nano on 2026-11-13:
  load and speak held 678 MB, releasing the session gave back 49 MB, a second load added about
  270 MB more. So `pond-server kokoro-gpu-helper --model <model.onnx>` is a child of the server
  (`GpuSpeech`): it loads the full-precision weights, writes a ready mark, then answers each pass
  it is sent on its standard input (token ids, the voice's style row, the speed) with the samples
  on its standard output. The server keeps the phonemizer, the cuts, the gaps and the check for a
  silent pass.
- **When it ends.** After the last unit of the speech, after 20 s with no pass, when a turn
  begins or a reply is interrupted (`begin_utterance`, `stop_speaking`), or when the server closes
  the pipe by exiting. Its memory is back as soon as it has exited.
- **Room for it.** Before it starts, the multimodal encoder is released if no generation holds
  the model (`release_idle_encoders`; the next spoken or picture turn loads it again in about
  2 s), and it starts only with `GPU_NEEDS_MB` (750) available. A released encoder's memory is
  waited for, up to 3 s: it is not yet available when the release returns. Otherwise the speech is made on
  the CPU as before.
- **Out of memory.** The helper sets its own `oom_score_adj` to 1000, so a kernel short of
  memory ends the helper, and the speech carries on from the CPU, before it ends the pond.
- **Failure.** A helper that does not start, exits or gives no audio within 30 s sends that pass
  to the CPU, and the helper is not tried again for ten minutes.
- **The weights.** `model.onnx` (326 MB) is fetched in the background at start, and again
  whenever a long speech finds it missing. The quantised files have no GPU kernels and
  `model_fp16.onnx` comes back as NaN on CUDA.
- **The switch.** `voice_tts_gpu_enabled` (Settings, Voice: "Faster long speech"), read as each
  long speech begins.

| Pass (Orin Nano, 2026-11-13) | Speech | CPU `q8`, 4 threads | CUDA |
|---|---|---|---|
| 53 tokens | 3.3 s | 3.6 s | 0.39 s |
| 107 tokens | 6.4 s | 7.0 s | 0.57 s |
| 178 tokens | 10.7 s | 12.1 s | 0.86 s |

The helper holds about 700 MB with the provider options in `load_on_gpu`, against 1,150 MB on
ONNX Runtime's defaults. A cold helper gave its first audio after 2.6 to 3.9 s alone and 3.9 to
6.8 s beside the running pond. While the language model decodes at the same instant as a pass, it
runs at about half speed (13 against 25 tokens a second); a helper that is loaded and quiet costs
it nothing.

Logs: `kind="kokoro_gpu_started"` (`load_ms`, `available_mb`), `kokoro_gpu_stopped` (`reason`:
`speech_ended`, `idle`, `cut_short`, `switched_off`, `failed`; `passes`, `held_ms`),
`kokoro_gpu_skipped` (`reason`: `memory`, `model_missing`), `kokoro_gpu_failed`,
`kokoro_gpu_weights_ready`, `kokoro_gpu_weights_failed`, and the encoder's own
`encoder_released` with `reason="room_wanted"`.

## When the GPU has no room for a transcription

In-process Whisper (`pond-adapters-whisper`, built with its `cuda` feature on the Jetson) keeps the
model weights on the GPU while it is loaded, and keeps one `whisper_state` per decode profile (`Engine`
in `in_process.rs`). The accurate profile's state is made at load and decodes a second of silence
there, which sizes its beam-search cache and reserves GGML's CUDA scratch pool. The wake-word
profile's state is made on its first use. After that a transcription allocates nothing, so a GPU
the LLM has filled does not fail it: the ignored CUDA test `a_kept_state_transcribes_on_a_full_gpu`
fills the GPU with states and still transcribes.

A state made per call would allocate on every call, and two of those allocations failing took the
Pond down:

- **Growing the beam-search cache.** whisper.cpp freed the caller's state, a double free and a
  `SIGBUS`. Fixed in the vendored source; see `vendor/whisper-rs-sys/POND-PATCH.md`.
- **Reserving the scratch pool on a state's first decode** (`cuMemAddressReserve` in
  `ggml-cuda.cu`). GGML aborts there by design. A kept state reserves its pool once, at load.

### Releasing Whisper while the model answers

Whisper is released after five idle seconds, and at once when a turn begins or someone uses the
app, so often while the language model is working. Until 2026-12-23 that could abort the Pond:
freeing Whisper destroyed a cuBLAS handle, which breaks a CUDA graph llama.cpp is capturing at that
moment. The handle is now kept and reused (`vendor/whisper-rs-sys/POND-PATCH.md`). The abort's last
line is `CUDA error: operation failed due to a previous error during capture`, with
`whisper_released` logged beside it. `operation not permitted when stream is capturing` is a
different fault: the call that failed is the one that synchronized, which llama.cpp's scratch pool
does when it runs out of room.

### What a state costs (measured on the Jetson with `base`, 2026-10-05)

One state is 170.6 MB:

| Part | Size |
|---|---|
| KV caches: self, cross and pad | 6.29 + 18.87 + 3.15 MB |
| Compute buffers: conv, encode, cross and decode | 17.24 + 23.09 + 4.66 + 97.29 MB |

Five-beam decoding grows the self cache to seven decoders' worth, 44.03 MB, so the accurate state
holds about 208 MB plus its scratch pool. That much was needed while any transcription ran anyway;
keeping it means it is not handed back to the LLM between calls. A pond serving only the
transcribe route holds just the accurate state; local voice mode adds the wake-word state, another
170.6 MB. Preparing the state adds about 0.7 s to startup.

### Logs

| `kind` | Meaning |
|---|---|
| `whisper_state_prepared` | The accurate state was made at load (`elapsed_ms`) |
| `whisper_state_created` | A state was made, with a running count; a count that keeps rising means states are being lost to panics and the allocations are back on the call path |
| `whisper_state_not_prepared` | Preparing at load failed; the first transcription will make the state, and can then fail with no room |
| `whisper_transcription_failed` | A transcription failed, typically next to Whisper's `failed to init ... allocator` and `failed to reserve graph buffers` |

On a failure the transcribe routes answer 500 with the reason and the wake-word loop moves to its
next window. Calls with the same profile share one state, so they run one at a time.

Whisper does not fall back to the CPU. On the Orin the CPU and GPU share memory, so a CPU retry
competes for what just ran out, and a CPU-resident second context would hold its weights all the
time to cover a failure that clears when the LLM's turn ends. If failures recur, shrink the LLM's
context, not Whisper.

## When the chat model hears the room

A chat model with an audio encoder hears the recording itself, so the room transcribes nothing: the
only Whisper left is the one that scans segments for a custom wake phrase. The ear's `Transcriber`
answers `NotTranscribed` for audio nobody read, which is a different answer from no words
(`Words("")`). Whether the model hears is asked again for every request
(`Transcriber::model_hears`), so a chat model changed while the room runs takes effect at the next
one: Whisper reads it if the new model cannot hear, however busy the pond is. The full model loads
for it only when 700 MB are available, as for `/transcribe`; below that tiny.en reads it, not the
wake-only copy, which hears only the first 7.7 s. Only the scan for a custom wake phrase waits for a
quiet pond; the wake itself claims the model for its turn, so a request held to that rule was read
by nobody.

**What the ear does with an untranscribed wake** (`EarRig::listen`). The endpointer counts the
voiced time of the request itself, in 32 ms steps: it leaves out the first 300 ms after the wake
phrase, which is the phrase running on, and anything heard in the first 400 ms of a sound the pond
began during the turn, which is the wake ping. Music that was already playing is not held against
the person, nor is a sound that lasts longer than a ping. A reminder would be: its echo is speech
too. So while somebody is listened to, the audio bus keeps announcements waiting and stops one that
is playing, which picks up again after the turn (`AudioBus::attend`); a pairing code waits to start
too. Once begun it goes on, and one cut off by the wake ping is read again from its start, all
within 120 s. Whatever is queued behind either does not wait with it. The 2 s after a reply count as
listening, since its follow-up starts a moment later. The hold lasts for as long as Whisper is still
reading the request. Music paused for a request stays paused until the request ends. The wake phrase
said again within the detector's 2 s cooldown is no second wake, but its speech (one second at most)
is taken back off the count. That needs the detector to hear the second phrase too; one it misses
still counts as speech.

| Voiced after the phrase | What happens |
|---|---|
| 250 ms or more | The whole recording, wake phrase included, is the request |
| Less | The ear listens on. The recording still starts at the wake, so it holds both parts, the 5 s wait for the request counts from now, and the voiced time of each part adds up |
| Nothing more is said, and there were 100 ms or more | The short recording is the request |
| Nothing more is said, and there was less | Back to the wake word, with no turn |

So a short command in the wake's own breath ("hey goose, lights off") is sent after the 5 s wait, and
a cough in that wait can be sent too. One word run into the phrase ("hey goose stop") can fall wholly
inside the 300 ms and is then taken for the phrase alone.

A segment, and a capture from outside the ear, have no place for the end of the phrase, so one second
of their speech is taken to be the phrase. tiny.en reads a segment's first 6 s for the wake phrase; if
that is all it could read, 500 ms or more of speech past the phrase still goes to the model as the
request.

**The wake word during a follow-up** opens a request of its own. The listen ends, and the loop
collects the wake as it does any other, so the request is asked by whoever said it. With a custom
phrase the ear does not look for the wake word while it listens, so another member must wait for the
follow-up to end.

**A voice that interrupts the reply** is recorded from its onset, though the reply was still playing
then: the ear had already told it from the echo. The 300 ms that raised the interrupt count as speech.

**When memory is short** the recording still goes to the model. The engine call
(`call_with_room` in `crates/pond-adapters-goose/src/provider_shim.rs`) gives back the Memory model
and the voice, tries again, drops earlier recordings, waits up to 20 s, and only then sends the
recording as words from tiny.en, or as a note that asks the person to say it again. A recording whose
words are already to hand (a custom phrase's scan) skips the 20 s wait. Once a recording has gone as
words it stays words, for the turn's later calls and for later turns.

**Follow-ups.** After a reply that asks something the room listens without the wake word. A model that
could not make out a noise asks for it again, so noise could feed itself turns. Nothing in a wordless
follow-up shows that it was understood unless the model called a tool, so those with no tool call are
counted in a row, and the wake word is needed again after one that holds under 600 ms of voiced time,
or after three. Words, a tool call or a wake start the count again. The cost: a short spoken answer
that leads to no tool call ("yes" to "shall I tell you a story?") closes the mic if the reply asks
something more, as does the third answer in a row of a quiz, and a television can take three turns.

**What is stored.** The turn's row is `[Voice note]`, as for a phone voice note without words. History
replay and summaries show it to the model as a recording heard in an earlier turn, and titles, memory
extraction and research briefs leave it out. Older rows say `[spoken]`; they are read
the same way, and clients are given `[Voice note]` for them. A wordless recording that no model can
hear makes no turn.

### What Goose heard

A voice note the model hears as sound leaves no words, so a misheard name looks like a wrong answer.
The chat shows words under a voice note only when the pond already has them: when memory was short and
the model was given a transcription in place of the sound. The engine adapter looks them up
(`Agent::words_used_for`), and they are kept in the message's note as `heard`, `by: whisper`. In a
room they are also told as a `heard` event before `turn_complete`. No model is called and nothing waits
for them. Any other voice note is shown as "Voice note", with nothing under it.

The recording is not kept, so the desktop's Regenerate asks again with the typed text and these words, and
is not offered for a voice note without them.

**Asking the model afterwards was tried and dropped (2026-12-27).** The idea was to ask the model that
heard the sound which words were in it, once its turn was over. Measured on six recordings with Gemma
E4B, one quantisation, on a Mac:

| How it was asked | Result |
|---|---|
| A question behind the turn's last call, with the sound still in the cache | Right on 1 of 6 |
| The same with two other wordings | 0 of 6 for both: it says it cannot access voice messages |
| The recording sent again with Google's documented transcription prompt | 5 of 6 finished: 3 right, 2 answered "no audio was provided". 24 to 166 s each |

A wrong caption is worse than none, since it blames the hearing for an answer that heard correctly, and
a minute of the model's time is too much for a caption. It was not tried on the Orin, or with another
quantisation or model, so this says nothing about those.

| `kind` | Meaning |
|---|---|
| `room_request_path` | What the ear did with what it heard (`path`, `voiced_ms`): `wake_recording`, `wake_words`, `wake_phrase_alone`, `wake_then_listening_on`, `short_request`, `recording`, `words`, `too_little_speech`, `only_noise`, `nothing_said`, `listen_ended`, and `capture_*` for a capture from outside the ear |
| `room_wake_in_a_listen` | The wake word ended a listen under way; its request is a new one |
| `room_listen_while_paused` | A listen asked for while the ear is paused ended at once |
| `voice_note_words` | A transcription had stood in for a voice note, and its words were looked up to be kept (`chars`) |
| `voice_turn_heard` | The model gets the recording (`seconds`, `voiced_ms`, `worded`) |
| `voice_turn_unheard` | A wordless recording had no model to hear it, so no turn was made |
| `voice_follow_up` | Whether the next listen is open (`listening`, `asked`, `unheard_follow_ups`) |
