# Worked Example: the Weather Tool

How "what's the weather?" reaches Open-Meteo and comes back, file by file. Use it as a map when
adding a tool backed by an outside service. The general port and adapter procedure is in
[Creating Ports and Adapters](creating-ports-and-adapters.md); the rules for MCP tools are in the
[GIAP MCP Server Design Standard](mcp-server-standard.md).

## The path of a request

```
user: "what's the weather?"
  GooseAdapter turn -> model calls giap-weather__get_current_weather {}
    WeatherMcpServer::get_current_weather        crates/pond-mcp-server/src/weather.rs
      AskedPlace: phone's place, else home       (same file)
      WeatherProvider::current_at() / current()  crates/pond-adapters-weather/src/lib.rs
        OpenMeteoWeatherAdapter (15 min cache)   crates/pond-adapters-weather/src/open_meteo.rs
          traced_send -> egress gate -> api.open-meteo.com
    result: a text block for the model + a [[[mcp-ui:weather:{...}]]] block for the user alone
  desktop renders the weather card; the model answers from the text
```

## 1. The port and the adapter

`WeatherProvider` is defined in `pond-adapters-weather`, not in `pond-core`: only the MCP server and
the server wiring use it, and no `pond-core` service does. A port that a core service consumes
belongs in `pond-core/src/<context>/ports/` instead.

```rust
#[async_trait]
pub trait WeatherProvider: Send + Sync {
    async fn current(&self) -> Result<WeatherData>;
    async fn current_for(&self, location: &str) -> Result<WeatherData>;
    async fn current_at(&self, point: PlacePoint, label: &str) -> Result<WeatherData>;
    async fn forecast(&self, days: u8) -> Result<ForecastData>;
    async fn forecast_for(&self, location: &str, days: u8) -> Result<ForecastData>;
    async fn forecast_at(&self, point: PlacePoint, label: &str, days: u8) -> Result<ForecastData>;
}
```

`OpenMeteoWeatherAdapter::new(latitude, longitude, location_name)` implements it:

- a named place is geocoded with `Geocoder` (`geocoding-api.open-meteo.com`); the configured home is
  geocoded from its name when only a name was saved;
- a name with a comma ("Westlands, Nairobi"), which the geocoder does not match, is looked up by its
  first part among ten namesakes, keeping the one whose region or country fits the rest; with none,
  the wider part is looked up, and used only when a further part confirms it or every place of that
  name is in one region of one country. "Springfield, Victoria" with no Springfield there is an error,
  not the first Victoria in the world. Saving the household's place uses `geocode_exact`, which never
  falls back to the wider part;
- a point (`PlacePoint`, always rounded to two decimals, about 1 km) is asked about directly, with no
  name search, and the result carries the caller's label;
- current conditions and forecasts are cached per place for 15 minutes. A point's entry holds no
  label, so two people near each other share the request and not the name, and expired entries are
  removed whenever one is added, so no trail of places builds up;
- every request goes through `traced_send`, which refuses it on an `offline` pond and records it as
  egress;
- `WeatherData::as_context_block()` and `ForecastData::as_context_block()` render the text the model
  reads.

Tests sit beside the code and run against `wiremock` (`with_base_url` points the adapter at the mock
server): parsing, the context block, the cache serving a second call, an API error.

```bash
cargo test -p pond-adapters-weather
```

## 2. The MCP server

`WeatherMcpServer` (`crates/pond-mcp-server/src/weather.rs`) holds an
`Option<Arc<dyn WeatherProvider>>` and the `SettingsRepository` (for home's timezone), and
exposes two tools:

| Tool | Parameters |
|---|---|
| `get_current_weather` | `location` (optional; omitted means where the speaker is, `home` means home) |
| `get_weather_forecast` | `location`; one day by `day` (days from today) or `date` (`YYYY-MM-DD`); else `days` (1 to 7 from today, default 3) |

- Parameters are all optional, with a flattened `extra` map; `resolve_location` also accepts
  `city`, `place`, `loc` and `where`.
- The tool chooses the place (`AskedPlace`), not the model: see
  [Which place](#which-place-the-tool-chooses-the-model-does-not).
- With no provider (weather not set up), the tool returns `CallToolResult::error` saying so, so the
  model does not try another way.
- A success is the context block, for the model, and a `[[[mcp-ui:weather:<json>]]]` block annotated
  for the user alone (`format::with_card`), which goose drops before the model and the desktop turns
  into a card. The context block is the shape other tools follow: a bracketed header, then
  `Label: value | Label: value`. The card is also served as the MCP App resource
  `ui://giap-weather/weather-card.html` (`crates/pond-mcp-server/apps/weather-card.html`), which
  `GET /api/v1/agent/tools` advertises on `get_current_weather`.
- Both tools ask for the same `weather` card with different payloads: `get_current_weather` sends one
  reading (`temperature`, `condition`, `humidity`, `wind_speed`, ...), `get_weather_forecast` sends
  `location` plus a `forecast` array of days (`date` as `YYYY-MM-DD`, `description`, `temp_max_c`,
  `temp_min_c`, `precipitation_probability_pct`, ...) and no reading. The dashboard tells them apart
  by shape in `pond-desktop/src/mcp-ui/cards/weatherPayload.ts`, as the phone does in
  `models/weather-card.ts`: a `forecast` array is a forecast card (a row per day, at most seven, the
  rest counted), a temperature or condition is the current card, and anything else is a plain
  "nothing to show" note (the spinner is only for the placeholder a card holds before its result
  arrives). Forecast dates are calendar days at the place, so they
  are parsed as local dates, not with `new Date("YYYY-MM-DD")` (midnight UTC, the previous day west
  of Greenwich). Renaming any of these fields breaks both clients, so change them together.
- Both payloads carry `place_kind`: `"home"` for the household's place, `"phone"` for where the asking
  phone is, and no field at all for a place asked for by name. The cards show "Home" or "Where your
  phone is" beside the place. The app card has no Refresh on a phone's place, which the Pond kept for
  that one message only.
- Dependencies arrive through `init_weather_deps(weather, settings)`; `spawn_weather_server` serves the server on the
  duplex pair Goose hands it.

### Which place: the tool chooses, the model does not

A phone whose person turned on "Tell Goose where this phone is" sends its place with each message:
`device_place` (a name) and `device_place_at` (a point rounded to about 1 km). The turn's context names
it for the model, but the weather tools do not depend on the model passing it on. It rides the live
turn's `DelegationAuthority`, which the tools read through `session_meta::turn_place`, and it goes when
the turn ends.

The line naming the place is true for that one message, so it is taken out of the engine's stored
message when the turn ends, or at the conversation's next turn if this one was cut off
(`transient_history.rs`, `location::without_device_place`). The rest of the message's context stays,
as later turns check it for memories already shown. **What it costs:** the next prompt differs from the
engine's cache at that line, so the model reads again from there: the rest of that message's context,
its tool calls and the reply, and never the system prompt or tools. A model with a sliding window
(Gemma) resumes from the newest window checkpoint before that line, which can be further back in the
conversation. The conversation is also written to disk once more per such turn. Only turns that carried
a place pay it. Not measured on a device; the engine logs each resume as `prompt prefill plan`.

| `location` | A phone's place came | None came |
|---|---|---|
| omitted, `here`, `my location`, `hapa` | the phone's place | home, and the result says none came |
| the phone's own place name, whole or up to its comma | the phone's place | searched for by name |
| `home`, `nyumbani` | home | home |
| anything else | searched for by name | searched for by name |

- The point is used when there is one, else the name.
- **Every result says whose place it is.** The text opens with `Where the phone is: ...` or
  `At home: ...`. When "here" had to mean home, it adds that no phone place came with the message and
  which app setting sends one. A household schedule's run that names no place asks for home, so it
  does not say that.
- **A failure never becomes home's weather.** If the phone's place cannot be looked up, the result is
  an error saying so.
- A helper is not told the phone's place, so its "here" is home.
- The tool descriptions are the same on every turn, whether or not a place came, so the prompt cache
  holds.
- Logs say `home`, `home_no_phone_place`, `phone` or `named`, never which place. `kind=turn_phone_place`
  says whether a name and a point came with a message.

### Which day: the tool counts, the model does not

On 2026-11-03 "the day after tomorrow" in Moscow was answered with 4 November: the model worked
the date out itself and got it wrong. The forecast tool now takes a count instead, so a relative day
needs no calendar arithmetic from the model:

| Asked | Parameters the model sends | Resolved by |
|---|---|---|
| today / leo | `day: 0` | the tool |
| tomorrow / kesho | `day: 1` | the tool |
| the day after tomorrow / kesho kutwa | `day: 2` | the tool |
| in three days / baada ya siku tatu | `day: 3` | the tool |
| a named date ("12 November") | `date: "2026-11-12"` | the model, then the tool matches it |
| this weekend, next Monday, any weekday | `days: 7`, then read the labelled day | the result's weekday labels |
| this week | `days: 7` | the tool |

- **Today is the place's.** The forecast's dates are the place's own (Open-Meteo's
  `timezone=auto`), so `day`, `date` and the labels count from the date there: `now` on the
  forecast's `utc_offset_seconds`, for where the phone is and for a place asked for by name. Someone
  from Nairobi asking in New York at 20:00 gets that evening, not the next day home has reached. A
  forecast with no offset counts on the household's clock with a `forecast_clock_unknown` warning.
- **At home, today is the household's:** `now` on `Settings::timezone` (`household_date`). An
  unparseable timezone, or settings that cannot be read, count on UTC with a
  `forecast_timezone_invalid` / `forecast_timezone_unread` warning, the same fallback as
  `agent_activations::local_date_label`.
- **Precedence.** `day` wins over `date`, and a `date` that disagrees with it is logged as
  `forecast_day_date_disagree`: the count cannot carry the arithmetic slip a date can. With neither,
  `days` covers that many days from today.
- **The result names the date.** A one-day result starts (after the line naming the place) with
  `Forecast for Thursday 5 November 2026 (today is Tuesday 3 November 2026).`, so the model repeats a
  date the tool worked out. Every day line of `ForecastData::as_context_block()` carries its weekday
  (`Thursday 2026-11-05: ...`).
- **Weekday names.** A seven-day window from today holds each weekday exactly once, so "Saturday",
  "this Monday" and "next Monday" all mean the one labelled day in `days: 7`, which is the coming
  one; on a Monday, plain "Monday" is today. "Next Monday" said on a Monday means a week ahead, which
  is beyond the seven days fetched: asked as `day: 7` or a date, the tool says what the forecast
  covers. No weekday parameter exists: the labels answer the question without schema bytes.
- **Out of range.** A day the forecast does not hold (`day: 9`, a date next month) is an error,
  `No forecast for 2026-11-12: the forecast covers 2026-11-03 to 2026-11-09. ...`, logged as
  `forecast_date_out_of_range`; another day is never substituted.
- **What it costs.** The tool block is part of every prompt prefix, pinned in
  `crates/pond-mcp-server/src/prefix_oracle.rs`. Adding `day` and the weekday guidance took the
  default block from 14,421 to 14,579 raw (pre-minification) bytes, +158, roughly 40 tokens of
  prefill on a cold turn; weekday names cost nothing further because the result labels the days.

## 3. Wiring

In `crates/pond-server/src/main.rs`, the provider is built from settings: `weather_enabled` plus a
place (`weather_latitude` / `weather_longitude`, or `weather_location_name`), resolved by
`pond_core::user_data::services::location::resolve`. Weather is not in `AppState`.

```rust
let weather: Option<Arc<dyn WeatherProvider>> = {
    let place = pond_core::user_data::services::location::resolve(&settings);
    if let (true, Some((lat, lon, loc))) = (settings.weather_enabled, place.weather_target()) {
        Some(Arc::new(OpenMeteoWeatherAdapter::new(lat, lon, loc)))
    } else {
        None
    }
};
```

It is passed to `register_giap_extensions`
(`crates/pond-adapters-goose/src/giap_registration.rs`), which, when `ext_weather_enabled` is on,
calls `init_weather_deps(weather, settings_repo)` and registers `giap-weather` as a Goose builtin. Its entry in
`TOOL_GROUPS` (`crates/pond-core/src/mcp/domain/tool_group.rs`) is what tool selection scores when
`tool_selection_mode` is `relevant`.

Two switches, then: `ext_weather_enabled` decides whether the tools exist; `weather_enabled` and a
place decide whether they have a provider behind them.

## Swapping the service

Implement `WeatherProvider` for another service, gate its requests through the egress gate as
`traced_send` does, and build it in place of `OpenMeteoWeatherAdapter` in `main.rs`. Nothing in the
MCP server or `pond-core` changes.
