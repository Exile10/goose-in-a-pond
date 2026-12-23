// The words a Pond's error lines are written with. A log line keeps only these, so a name, a
// sentence in any language or an id is hidden without having to be recognised as one.
// Never add a word that is also a person's name (will, mark, grace, lane...); redactLog.test.ts checks.

const WORDS = `
a an the this that these those it its and or but not no none nothing never as at by for from in into
of off on onto out over per to until up down with without within again already also another any both
each else every few first further instead just last least less longer more most now once only other
own same some still than then there too twice very when where whether which while yet
is are was were be been being am has have had having do does did done can cannot could should would
must can't couldn't didn't doesn't isn't wasn't won't wouldn't hasn't haven't aren't weren't

abandoned abnormally aborted absent accept accepted access account accounts acquire action actions
activate activation active add added address addresses advertisement advertising agent agents ahead
allocate allocation allowed answer answered answering answers api app applied apply applying armed
arm arrived aside assignment assistant attach attached attachment attempt attempts audio audit
authenticate authentication authorise authorised authorization auto available
back backend background backup bad batch before began behind binary bind block blocked body bound
broken browser budget buffer build built builtin builtins bus busy byte bytes
cache cached calendar called camera cameras cancelled candidate capability capture carried catalog
catalogue caught certificate chain change changed channel characters chars check checked checks
checksum child chunk claim claimed classifier cleanup clear client clock close closed code column
command commands compile complete completed compaction component config configuration configured
connect connected connecting connection connections connector connectors consolidation constraint
consumer contain contains content context continue control controller conversation coordinator copy
corrupt count crashed create created creating credential credentials current currently
daemon damaged dashboard data database deadline declined decode decoder default defaults delay
delegation delete deleted deleting delivered delivery denied dependency desktop detected detector
developer device devices digest directory disabled disconnect disconnected discovery disk dispatch
download downloaded downloading driven driver dropped dropping due duplicate during
early edit embedded embedding embeddings empty enable enabled encode encoder encrypted end ended
endpoint engine enrolled enrollment enter entries entry environment error errors escape event events
exceeded exceeds exchange exclusive exist existing exists exit exited expected expire expired export
extension extensions extra extraction extras
face factory fail failed failing fails failure failures fall fallback falling falls fatal feature
fetch fetched fetching field fields file files filter find finish finished fire firing flush
folder forecast forget forgetting format found frame free full
gateway generated generation get give given giving gone granted group
halted handler handshake header headers health heartbeat helper helpers held higher history hook
hooks host hot household
identity idle ignored ignoring image images import incompatible index inference init initialise
initialize initialized input insert install installed instance intent intention interface internal
interrupted invalid issue issued item items
job jobs join keep keeping keeps kept kernel key keys keyword knowledge
language later latest launch layer length library lifetime limit limits line lines link list listed
listen listener listening lists live load loaded loader loading loads local locate location lock
locked log logged login logs long loop lost low lower
machine main malformed manager manifest match matched matches maximum media member members memories
memory mesh message messages metadata microphone migration migrations minimum mismatch missed missing
mock mode model models module monitor motion mount move moved
name named names native need needed needs network networking networks new newer next node noise
notice notification notifications null number
object occurrence offline older online open opened opening operation option optional order output
overflow overlay owner
package packet pair paired pairing panic panicked parse parsed parser parsing partial pass passed
path pause paused payload peer pending permission permissions persist persisted persisting phone phones
picture pictures pipe plan platform player playing point policy pond poisoned pool port position
prefill prepare present previous primary privilege process processes processing profile profiles
program prompt prompts proposal protocol provider providers provision pruning publish pull push
query queue queued quit quota
ran range rate raw reach reached read readable reader reading ready reason reasoning receive received
receiver receiving recipe recognition reconnect reconnecting record recorded recording records recover
recovered recovery redirect refresh refused refusing register registered registering registrar
registration registry reject rejected relay release released reload remains remote removal remove
removed removing renew renewal repair repeat replace replaced reply report reported repository request
requested requests require required requires reset resolve resolved resolver resource resources
response responses rest restart restarted restarting restarts restore restored result results resume
resumed retried retries retry retrying return returned returns review reviewer revocation revoke
revoked role roles rollback room rooms root route routes row rows rule rules run runner running runs
runtime
save saved saving scan schedule scheduled scheduler schedules schema script search second seconds
secret secrets section seed select send sender sending sensor sensors sent sequence server servers
service services session sessions set setting settings setup shared shell short shut shutdown sign
signal signature silent silently size skip skipped skipping slot slow snapshot socket software source
space spawn spawned speaker speech split stalled start started starting startup starts state
statement station status stay stays step stop stopped stopping stops storage store stored stream
streaming string subagent submodule subscribe subscriber succeed supervisor support supported survive
switch sync synchronise synthesis system
table tables take taken target task tasks telemetry template temporary terminated test text thread
threads time timed timeout title token tokens tool tools total trace tracing transaction transcript
transcription transfer transport tried trigger truncated try trying tunnel turn type
unable unauthorized unavailable unexpected unexpectedly unfinished unique unit unknown unload
unloaded unnamed unreachable unreadable unrecognised unrecognized unsupported unused update updated
updating upload usable usage use used user using
valid validate validation value values vector version vision voice volume
wait waited waiting wake wallet warmup warning watch weather web window wireless worker workers
working worse write writer writing written wrong zone

acceleration admin after alone booking caller came cpu development dns drafter errand espeak exceed
gave genuinely getting giap goose here id ids llamafile lookup mdns notices onboarding one onnx
outside persona pinned plaintext proactive prune reminder reminders ride rides selection shipped so sqlite
station's them they travel treating verify voices whisper whose
`;

/** Lower-case words, matched whole. */
export const LOG_WORDS: ReadonlySet<string> = new Set(WORDS.split(/\s+/).filter(Boolean));

/** The capitalised words the Pond's errors open with. "Can", "Long" and "Job" are names too, so they are not here. */
export const OPENERS: ReadonlySet<string> = new Set([
  "Cannot", "Could", "Download", "Error", "Failed", "Invalid", "Missing", "No", "Scheduled", "The", "Unable",
  "Unexpected", "Unknown",
]);

const EXTENSIONS = ["context", "device", "device_control", "knowledge", "memory", "schedule", "sensor", "travel", "weather"];

/** Joined words, matched whole: any other could be a device id, a host or a task ("camera-room"). */
export const COMPOUNDS: ReadonlySet<string> = new Set([
  "built-in", "list_tools", "long-task", "mesh_identity_secret", "re-authorise", "re-enter", "read-only", "run_now",
  "whisper-rs",
  ...EXTENSIONS.flatMap((name) => [`spawn_${name}_server`, `init_${name}_deps`]),
]);

/** What the Pond's own errors say after a colon, copied from its `error!` calls. Never add one with a variable part. */
export const FIXED_PHRASES: ReadonlySet<string> = new Set([
  "a shipped role does not parse",
  "could not queue the remote revocation; refusing to remove the device while its remote access would survive",
  "could not revoke sessions; refusing to remove the device while its access would survive",
  "error returned from database",
  "no review runs and no intention is carried out",
  "shipped role does not parse",
  "starting with NO schedules and NO rules",
  "stopped before it finished",
  "the reset task ended without an answer",
]);

/** Product and protocol names, matched in exactly this case. */
export const LOG_TERMS: ReadonlySet<string> = new Set([
  "API", "APNs", "ASR", "BLE", "BlueZ", "Bluetooth", "Breez", "CPU", "CPace", "CSV", "CUDA", "CalDAV",
  "DB", "DHCP", "DNS", "EOF", "FCM", "FTS5", "GGUF", "GIAP", "GPU", "Goose", "GooseAdapter", "HTTP",
  "HTTP/2", "HTTPS", "Headscale", "ID", "IMAP", "IO", "IP", "IPv4", "IPv6", "JSON", "KV", "Kokoro",
  "LAN", "LLM", "LiteRT", "LiteRT-LM", "LlamaCppEngine", "MCP", "MQTT", "MTP", "Matter", "NULL",
  "NetworkManager", "OAuth", "ONNX", "OOM", "Ollama", "PIN", "Pond", "Pond's", "QR", "RAM",
  "REST", "RTSP", "SCRFD", "SQL", "SQLite", "SSE", "SSL", "Silero", "Spark", "Spotify", "TCP", "TLS",
  "TOML", "TTS", "UDP", "URL", "USB", "UTC", "UTF-8", "Uber", "VAD", "VRAM", "WebSocket", "Whisper",
  "Wi-Fi", "WiFi", "llama.cpp", "mDNS", "ngrok",
]);

/** Faults the operating system and libraries report in fixed words. Longer wordings come first. */
export const KNOWN_FAULTS: ReadonlyArray<readonly [RegExp, string]> = [
  [/\bconnection refused\b/i, "connection refused"],
  [/\bconnection reset\b/i, "connection reset"],
  [/\bconnection aborted\b/i, "connection aborted"],
  [/\bconnection closed\b/i, "connection closed"],
  [/\bbroken pipe\b/i, "broken pipe"],
  [/\b(?:timed out|time-?out|deadline has elapsed)\b/i, "timed out"],
  [/\b(?:no route to host|host is unreachable|network is unreachable)\b/i, "network unreachable"],
  [/\b(?:dns error|failed to lookup address|name or service not known)\b/i, "address lookup failed"],
  [/\baddress already in use\b/i, "address already in use"],
  [/\bcertificate\b.*\bexpired\b/i, "certificate expired"],
  [/\b(?:invalid peer certificate|unknown ?issuer|self.signed certificate)\b/i, "certificate not trusted"],
  [/\bhandshake (?:failure|failed)\b/i, "handshake failed"],
  [/\bpermission denied\b/i, "permission denied"],
  [/\bno such file or directory\b/i, "no such file or directory"],
  [/\bno space left on device\b/i, "no space left on device"],
  [/\bread-only file system\b/i, "read-only file system"],
  [/\btoo many open files\b/i, "too many open files"],
  [/\bdevice or resource busy\b/i, "device or resource busy"],
  [/\b(?:cannot allocate memory|out of memory|failed to allocate)\b/i, "out of memory"],
  [/\bdatabase is locked\b/i, "database is locked"],
  [/\bdisk image is malformed\b/i, "database is malformed"],
  [/\bdisk i\/o error\b/i, "disk I/O error"],
  [/\bno such table\b/i, "no such table"],
  [/\bno such column\b/i, "no such column"],
  [/\b(?:unique|foreign key|not null|check) constraint failed\b/i, "database constraint failed"],
  [/\bmigration \d+ was previously applied but\b/i, "an applied migration changed"],
  [/\b(?:eof while parsing|unexpected (?:eof|end of file|end of input))\b/i, "data ended early"],
  [/\b(?:missing field|unknown field|unknown variant|invalid type|expected value at)\b/i, "data in an unexpected shape"],
  [/\bchannel closed\b/i, "channel closed"],
  [/\bpanicked\b/i, "panicked"],
  [/\btoo many requests\b/i, "too many requests"],
  [/\bunauthori[sz]ed\b/i, "unauthorized"],
  [/\bforbidden\b/i, "forbidden"],
  [/\bbad gateway\b/i, "bad gateway"],
  [/\bservice unavailable\b/i, "service unavailable"],
  [/\binternal server error\b/i, "internal server error"],
  [/\bnot found\b/i, "not found"],
];
