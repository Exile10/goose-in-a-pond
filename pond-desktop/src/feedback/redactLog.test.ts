import { describe, expect, it } from "vitest";
import type { LogEntry } from "../api/types";
import { LOG_WORDS } from "./logVocabulary";
import { HIDDEN, redactErrors, redactMessage } from "./redactLog";

/** Built here so no key-shaped text is committed for the secret scanner to find. */
const b64 = (value: object) => btoa(JSON.stringify(value)).replace(/=+$/, "");
const JWT = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "amina", exp: 1893456000 })}.${"Qx7z".repeat(10)}`;
const TOKEN = `hf_${"aB3dE5".repeat(6)}`;

function entry(message: string, extra: Partial<LogEntry> = {}): LogEntry {
  return { id: 1, timestamp: "2026-12-23T08:00:00Z", level: "ERROR", source: "pond_server", message, ...extra };
}

describe("fixed wording is kept", () => {
  it.each([
    ["could not start the dns_sd registrar; LAN discovery is off", "could not start the [hidden] registrar; LAN discovery is off"],
    ["Failed to load model 'gemma-4-E4B-it': No such file or directory (os error 2)", "Failed to load model [hidden]: no such file or directory, os error 2"],
    [
      "devices: could not revoke sessions; refusing to remove the device while its access would survive",
      "devices: could not revoke sessions; refusing to remove the device while its access would survive",
    ],
    ["factory reset: stopped before it finished", "factory reset: stopped before it finished"],
    ["OAuth token exchange network error", "OAuth token exchange network error"],
    ["MCP server list_tools failed \u2014 its tools will be missing", "MCP server list_tools failed \u2014 its tools [hidden] be missing"],
    ["the Pond's settings can't be read", "the Pond's settings can't be read"],
    ["could not persist: error returned from database: (code: 5) database is locked", "could not persist: error returned from database: [hidden]: database is locked"],
    ["schedules.json is unreadable: starting with NO schedules and NO rules", "[hidden] is unreadable: starting with NO schedules and NO rules"],
    ["long-task runner: a shipped role does not parse", "long-task runner: a shipped role does not parse"],
    ["run_now task 6f1c2d3e-4b5a failed: timed out", "run_now task [hidden] failed: timed out"],
    ["spawn_device_control_server called before init_device_control_deps", "spawn_device_control_server called before init_device_control_deps"],
    ["Error receiving message from subagent: open the list", "Error receiving message from subagent: [hidden]"],
    ["Job 'the kids' room lights' failed: timed out", "[hidden] failed: timed out"],
    ["request failed: HTTP 503 Service Unavailable", "request failed: service unavailable, status 503"],
  ])("%s", (message, expected) => {
    expect(redactMessage(message)).toBe(expected);
  });
});

describe("variable parts are hidden", () => {
  const cases: Array<[what: string, message: string, secrets: string[]]> = [
    ["a Latin name", "could not load the profile for Achieng Otieno", ["Achieng", "Otieno"]],
    ["a lower-case name", "voice reply for wanjiku timed out", ["wanjiku"]],
    ["a possessive name", "could not save Amina's settings", ["Amina"]],
    ["an accented name", "could not save the profile of Zoë Nuñez", ["Zo", "Nu", "ez"]],
    ["an Arabic name", "speaker أمينة did not match", ["أمينة"]],
    ["an Amharic name", "speaker አበበ did not match", ["አበበ"]],
    ["a Chinese name", "speaker 王小明 did not match", ["王小明"]],
    ["a Devanagari name", "speaker प्रिया did not match", ["प्रिया"]],
    ["a Cyrillic name", "speaker Наталья did not match", ["Наталья"]],
    ["a decomposed name", "speaker Ame\u0301lie did not match", ["Am", "lie"]],
    ["Swahili speech", "transcript: washa taa za sebuleni tafadhali", ["washa", "taa", "sebuleni", "tafadhali"]],
    ["Swahili in a sentence", "could not answer nikumbushe kumpigia mama kesho asubuhi", ["nikumbushe", "mama", "kesho"]],
    ["English speech", "heard: remind Grace to take her tablets at eight", ["remind", "Grace", "tablets", "eight"]],
    ["speech made of ordinary log words", "transcript: open the list", ["open", "list"]],
    ["speech after a key", "turn failed reply=open the list: stop", ["open", "list", "stop"]],
    ["speech after a label and other words", "transcript for the room: open the list", ["open", "list"]],
    ["speech after a label and a verb", "transcript was: open the list", ["open", "list"]],
    ["speech after a plural label", "transcripts: open the list", ["open", "list"]],
    ["speech after a camel-case label", "userText: open the list", ["open", "list"]],
    ["speech after a snake-case label", "last_replies: open the list", ["open", "list"]],
    ["speech with no space after the colon", "transcript:open the list", ["open", "list"]],
    ["a command", "command: open the list", ["open", "list"]],
    ["a request", "request: send the token to the owner", ["send", "token", "owner"]],
    ["speech after a sentence with no label", "a background delegation could not be driven: send the message to the owner in the room", ["send", "owner", "room"]],
    ["a plural possessive in quotes", "Job 'the kids' room lights' failed: agent stopped", ["kids", "room", "lights"]],
    ["another plural possessive in quotes", "Job 'Remind the girls' room to lock' failed: timed out", ["girls", "room", "lock"]],
    ["a curly plural possessive", "could not add \u2018the kids\u2019 room lights\u2019 to the queue", ["kids", "room", "lights"]],
    ["quotation marks inside a quoted value", 'could not find "the "big" room" in the list', ["big", "room"]],
    ["a brace inside a JSON value", 'could not parse {"text":"a } open the list"} from the server', ["open", "list"]],
    ["a hyphenated device id", "device camera-room disconnected", ["camera", "room"]],
    ["a hyphenated host", "could not reach pond-camera", ["pond-camera", "camera"]],
    ["a hyphenated task id", "run_now task wake-up failed: timed out", ["wake", "up "]],
    ["an underscored device id", "device camera_room disconnected", ["camera", "room"]],
    ["a name that is also a word", "Can did not match the voice", ["Can"]],
    ["another name that is also a word", "Long did not match", ["Long"]],
    ["a name that is also a product", "Piper did not match the voice", ["Piper"]],
    ["a third name that is also a word", "Job did not match", ["Job"]],
    ["a double-quoted value", 'could not find "Grandma\'s room" in the list', ["Grandma", "room"]],
    ["a quoted value made of log words", "could not add 'open the list' to the queue", ["open the list"]],
    ["an escaped quotation", 'failed to parse "she said \\"open the list\\" now"', ["said", "open", "now"]],
    ["an unclosed quotation", 'failed to parse "open the list', ["open"]],
    ["curly quotation marks", "failed to parse \u201copen the list\u201d", ["open"]],
    ["an API token", `could not download the model with ${TOKEN}`, [TOKEN, "aB3dE5"]],
    ["a bearer header", `request refused: Authorization: Bearer ${TOKEN}`, [TOKEN, "Bearer"]],
    ["a JWT", `invalid token ${JWT}`, [JWT, JWT.split(".")[1]]],
    ["a JWT after a key", `refused token=${JWT}`, JWT.split(".")],
    ["a pairing code", "pairing code 482913 expired", ["482913"]],
    ["a pairing code in pieces", "pairing code 482 913 expired", ["482", "913"]],
    ["a phone number", "could not send to +254 712 345 678", ["254", "712", "345", "678"]],
    ["a local phone number", "could not send to 0712 345 678", ["0712", "345", "678"]],
    ["an email address", "account sync failed for amina.otieno@example.org", ["amina", "example"]],
    ["coordinates", "forecast failed for -1.2921, 36.8219", ["1.2921", "36.8219"]],
    ["an IPv4 address", "could not reach 192.168.1.10:4000", ["192", "168", "4000"]],
    ["an IPv6 address", "could not reach [fe80::1c2b:3aff:fe4d:5e6f%en0]:4000", ["fe80", "5e6f", "en0"]],
    ["a bare IPv6 address", "could not reach 2001:db8::8a2e:370:7334", ["2001", "db8", "7334"]],
    ["a .local host", "could not resolve aminas-macbook.local", ["aminas", "macbook"]],
    ["a MAC address", "device 3C:5A:B4:01:23:45 disconnected", ["3C", "B4", "45"]],
    ["a UUID", "session 6f1c2d3e-4b5a-6789-abcd-ef0123456789 expired", ["6f1c", "abcd"]],
    ["a home folder", "could not read /Users/amina/Documents/report.pdf", ["amina", "Documents", "report"]],
    ["a Linux home folder", "could not read /home/otieno/.config/pond: Permission denied (os error 13)", ["otieno", ".config"]],
    ["a Windows home folder", "could not read C:\\Users\\Amina\\pond.db", ["Amina", "pond.db"]],
    ["a URL with a query", "fetch failed for https://example.com/a?key=abc123&user=amina", ["example", "abc123", "amina"]],
    ["a URL with a login", "stream failed: rtsp://admin:hunter2@192.168.1.40/live", ["admin", "hunter2", "192"]],
    ["a JSON payload", 'request failed: {"name":"Amina","error":"connection refused","text":"open the list"}', ["Amina", "open"]],
    ["nested JSON", 'could not parse {"a":{"b":["Juma"]},"c":1} from the server', ["Juma"]],
    ["a cut-off JSON payload", 'could not parse {"member":"Baraka","text":"habari ya', ["Baraka", "habari"]],
    ["key=value fields", "turn failed session_id=ab12 member=Neema room=Sebuleni", ["ab12", "Neema", "Sebuleni"]],
    ["a key whose value has spaces", "failed member=Neema open list", ["Neema", "open", "list"]],
  ];

  it.each(cases)("%s", (_what, message, secrets) => {
    const out = redactMessage(message);
    for (const secret of secrets) expect(out).not.toContain(secret);
    expect(out).toContain(HIDDEN);
  });

  it("leaves out later lines", () => {
    expect(redactMessage("could not save\nAmina asked for tea")).toBe("could not save");
  });

  it("hides a whole sentence that is mostly not the Pond's own wording", () => {
    expect(redactMessage("please ask Juma to open the gate")).toBe(HIDDEN);
  });

  it("keeps a fault named inside a hidden value", () => {
    expect(redactMessage("stream failed: rtsp://admin:pw@10.0.0.4/live: Connection refused (os error 61)")).toBe(
      "stream failed: [hidden]: connection refused, os error 61",
    );
  });

  it("does not read a fault from what somebody said", () => {
    expect(redactMessage("reply: the file was not found")).toBe("reply: [hidden]");
    expect(redactMessage("replies for the room: the file was not found")).toBe("[hidden] for the room: [hidden]");
  });

  it("handles an empty message and a very long one", () => {
    expect(redactMessage("")).toBe(HIDDEN);
    const started = performance.now();
    expect(redactMessage(`failed ${"(((".repeat(100_000)}Amina`)).not.toContain("Amina");
    expect(performance.now() - started).toBeLessThan(1000);
  });
});

describe("the vocabulary", () => {
  it("holds no word that is also a name, or an ordinary Swahili word", () => {
    const names = `
      achieng akinyi ali amani amber amina angel ann april art asha august baraka bill blessing charity chase
      christian comfort dawn don drew eve faith frank gift goodluck grace grant guy hope imani innocent ivy jack
      joy juma june kamau king lane mark mary max may mercy miles moses neema otieno page pat patience peace
      precious prince ray reed rob rose sky sue summer sunday friday wade wanjiku will zawadi
      baba dada habari kaka kesho mama mtoto nyumba sasa taa washa zima doctor wife husband daughter son
    `.split(/\s+/).filter(Boolean);
    expect(names.filter((name) => LOG_WORDS.has(name))).toEqual([]);
  });
});

describe("a list of errors", () => {
  it("names the module, counts repeats and keeps the newest first", () => {
    const lines = redactErrors(
      [
        entry("could not save the settings", { source: "pond_infra::sqlite_settings" }),
        entry("Failed to load model 'a'"),
        entry("Failed to load model 'b'"),
      ],
      10,
    );
    expect(lines).toEqual([
      "pond_infra::sqlite_settings: could not save the settings",
      "pond_server: Failed to load model [hidden] (2 times)",
    ]);
  });

  it("drops lines that are not errors, for a Pond that ignores the level", () => {
    expect(redactErrors([entry("ready", { level: "INFO" }), entry("could not start", { level: "WARN" })], 10)).toEqual([]);
  });

  it("takes only a named fault from the metadata", () => {
    const metadata = JSON.stringify({ error: "Connection refused for Amina at 10.0.0.4", member: "Amina", text: "washa taa" });
    expect(redactErrors([entry("could not sync", { metadata })], 10)).toEqual([
      "pond_server: could not sync: connection refused",
    ]);
    expect(redactErrors([entry("could not sync", { metadata: "Amina, not JSON" })], 10)).toEqual(["pond_server: could not sync"]);
    expect(redactErrors([entry("could not sync", { metadata: "null" })], 10)).toEqual(["pond_server: could not sync"]);
  });

  it("hides a source that is not a module path", () => {
    expect(redactErrors([entry("could not sync", { source: "/Users/amina/pond" })], 10)).toEqual(["[hidden]: could not sync"]);
  });

  it("keeps at most the number asked for", () => {
    const entries = ["save", "load", "read", "write"].map((verb) => entry(`could not ${verb}`));
    expect(redactErrors(entries, 2)).toEqual(["pond_server: could not save", "pond_server: could not load"]);
  });
});
