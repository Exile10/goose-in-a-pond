//! Place name → coordinates via the free, keyless Open-Meteo Geocoding API.

use anyhow::{Context, Result};
use std::time::Duration;

// ── Response shape ───────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct GeoResponse {
    results: Option<Vec<GeoResult>>,
}

#[derive(serde::Deserialize)]
struct GeoResult {
    name: String,
    latitude: f64,
    longitude: f64,
    country: Option<String>,
    /// The state, province or county, e.g. `Nairobi County`.
    admin1: Option<String>,
    /// The district within it.
    admin2: Option<String>,
    /// ISO 3166-1 alpha-2, e.g. `KE`.
    country_code: Option<String>,
    /// Open-Meteo's zone for this point: a second opinion on a stale system timezone.
    timezone: Option<String>,
}

impl GeoResult {
    /// Whether every comma-separated part of `wider` names this place's region or country.
    fn lies_in(&self, wider: &str) -> bool {
        let around: Vec<_> = [
            &self.admin1,
            &self.admin2,
            &self.country,
            &self.country_code,
        ]
        .into_iter()
        .flatten()
        .map(|name| plain(name))
        .collect();
        wider
            .split(',')
            .map(plain)
            .all(|part| !part.is_empty() && around.contains(&part))
    }

    /// Whether `other` has this place's name in a different country or region. A region or country
    /// the geocoder leaves out counts as different.
    fn has_namesake_in(&self, other: &Self) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => plain(a) == plain(b),
            _ => false,
        };
        plain(&self.name) == plain(&other.name)
            && !(same(&self.country, &other.country) && same(&self.admin1, &other.admin1))
    }
}

/// A region's name without its kind, so "Nairobi County" and "Nairobi Area" are both "nairobi",
/// and the two countries people abbreviate otherwise than ISO does by their code.
fn plain(name: &str) -> String {
    const KINDS: &[&str] = &["county", "region", "province", "district", "state", "area"];
    let name = name
        .to_lowercase()
        .split_whitespace()
        .filter(|word| !KINDS.contains(word))
        .collect::<Vec<_>>()
        .join(" ");
    match name.as_str() {
        "uk" => "gb".to_string(),
        "usa" => "us".to_string(),
        _ => name,
    }
}

// ── Public types ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct GeoLocation {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub country: String,
    /// ISO 3166-1 alpha-2, e.g. `KE`, when the geocoder says.
    pub country_code: Option<String>,
    /// The zone the geocoder believes this point is in, when it says.
    pub timezone: Option<String>,
}

/// How many places sharing a name to look through for the one in the region asked about.
const NAMESAKES: usize = 10;

/// How many comma-separated parts of a name are tried, so a long list is not many requests.
const MAX_PARTS: usize = 3;

/// A wider part this short is an abbreviation ("TX", "UK"), which finds some unrelated place.
const ABBREVIATION_CHARS: usize = 3;

const NOT_FOUND: &str = "no place by that name was found";

// ── Geocoder ─────────────────────────────────────────────────────────────────

pub struct Geocoder {
    client: reqwest::Client,
    base_url: String,
}

impl Geocoder {
    /// Create with the real Open-Meteo geocoding endpoint.
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            base_url: "https://geocoding-api.open-meteo.com".to_string(),
        }
    }

    /// Create pointing at a custom base URL (tests with wiremock).
    pub fn with_base_url(client: reqwest::Client, base_url: impl Into<String>) -> Self {
        Self {
            client,
            base_url: base_url.into(),
        }
    }

    /// Resolve a place name (e.g. "Kisumu") to coordinates: the geocoder's best match anywhere.
    ///
    /// The geocoder matches no name with its region after a comma, so "Westlands, Nairobi" is the
    /// Westlands in Nairobi, else Nairobi itself when only one place goes by that name; never a
    /// namesake elsewhere. The error does not repeat the name, which may be where a person is and
    /// would be logged.
    pub async fn geocode(&self, query: &str) -> Result<GeoLocation> {
        let mut rest = query.trim();
        let mut found = self.named(rest).await?;
        for _ in 1..MAX_PARTS {
            let Some((_, wider)) = rest.split_once(',').filter(|_| found.is_none()) else {
                break;
            };
            rest = wider.trim();
            if rest.chars().count() <= ABBREVIATION_CHARS {
                break;
            }
            found = match rest.contains(',') {
                true => self.in_its_region(rest).await?,
                false => self.only_one_named(rest).await?,
            };
            if found.is_some() {
                tracing::info!(
                    kind = "geocode_widened",
                    "a place was not found by its own name; using the wider place it is in"
                );
            }
        }
        found.map(located).context(NOT_FOUND)
    }

    /// [`geocode`](Self::geocode) without its fallback to the wider place, for a position that is
    /// saved under the name as typed: the place itself, or an error.
    pub async fn geocode_exact(&self, query: &str) -> Result<GeoLocation> {
        self.named(query.trim())
            .await?
            .map(located)
            .context(NOT_FOUND)
    }

    /// The best match for the whole of `said`, else its first part where the rest says it is.
    async fn named(&self, said: &str) -> Result<Option<GeoResult>> {
        match self.matches(said, None, 1).await?.into_iter().next() {
            Some(found) => Ok(Some(found)),
            None => self.in_its_region(said).await,
        }
    }

    /// The place called `said`'s first part that lies in every part after it.
    async fn in_its_region(&self, said: &str) -> Result<Option<GeoResult>> {
        let Some((first, wider)) = said.split_once(',') else {
            return Ok(None);
        };
        let first = first.trim();
        if first.is_empty() {
            return Ok(None);
        }
        let namesakes = self.matches(first, None, NAMESAKES).await?;
        Ok(namesakes.into_iter().find(|place| place.lies_in(wider)))
    }

    /// The best match for `name`, unless a place of the same name lies in another region or country.
    async fn only_one_named(&self, name: &str) -> Result<Option<GeoResult>> {
        let mut matches = self.matches(name, None, NAMESAKES).await?.into_iter();
        let best = matches.next();
        let ambiguous = best
            .as_ref()
            .is_some_and(|best| matches.any(|other| best.has_namesake_in(&other)));
        if ambiguous {
            tracing::debug!(
                kind = "geocode_ambiguous",
                "a wider place's name is shared by places apart; not guessing between them"
            );
        }
        Ok(best.filter(|_| !ambiguous))
    }

    /// Up to `count` places the name could mean, in the geocoder's order; only in
    /// `country_code` (ISO 3166-1 alpha-2) when given. Empty when nothing matches.
    pub async fn search(
        &self,
        query: &str,
        country_code: Option<&str>,
        count: usize,
    ) -> Result<Vec<GeoLocation>> {
        Ok(self
            .matches(query, country_code, count)
            .await?
            .into_iter()
            .map(located)
            .collect())
    }

    /// [`search`](Self::search)'s matches as the geocoder gives them, with their regions.
    async fn matches(
        &self,
        query: &str,
        country_code: Option<&str>,
        count: usize,
    ) -> Result<Vec<GeoResult>> {
        let mut url = format!(
            "{}/v1/search?name={}&count={count}&language=en",
            self.base_url,
            urlencoding::encode(query),
        );
        if let Some(code) = country_code {
            url.push_str(&format!("&countryCode={}", urlencoding::encode(code)));
        }

        tracing::debug!(count, "geocoding a place name");

        let resp = crate::traced_send(self.client.get(&url).timeout(Duration::from_secs(5)), &url)
            .await
            .context("geocoding request failed")?
            .error_for_status()
            .map_err(reqwest::Error::without_url)
            .context("geocoding API returned error status")?;

        let geo: GeoResponse = resp
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("failed to parse geocoding response")?;

        Ok(geo.results.unwrap_or_default())
    }
}

fn located(result: GeoResult) -> GeoLocation {
    let name = match &result.country {
        Some(country) => format!("{}, {}", result.name, country),
        None => result.name.clone(),
    };
    GeoLocation {
        name,
        latitude: result.latitude,
        longitude: result.longitude,
        country: result.country.unwrap_or_default(),
        country_code: result.country_code,
        timezone: result.timezone,
    }
}

// ── The port ─────────────────────────────────────────────────────────────────

/// This geocoder as the core's [`PlaceLookup`].
#[async_trait::async_trait]
impl pond_core::user_data::ports::place_lookup::PlaceLookup for Geocoder {
    async fn by_name(
        &self,
        query: &str,
    ) -> Result<pond_core::user_data::ports::place_lookup::PlaceFix> {
        Ok(fix(self.geocode(query).await?))
    }

    async fn candidates(
        &self,
        query: &str,
        country_code: Option<&str>,
        limit: usize,
    ) -> Result<Vec<pond_core::user_data::ports::place_lookup::PlaceCandidate>> {
        Ok(self
            .search(query, country_code, limit)
            .await?
            .into_iter()
            .map(
                |g| pond_core::user_data::ports::place_lookup::PlaceCandidate {
                    country_code: g.country_code.clone(),
                    fix: fix(g),
                },
            )
            .collect())
    }
}

fn fix(g: GeoLocation) -> pond_core::user_data::ports::place_lookup::PlaceFix {
    pond_core::user_data::ports::place_lookup::PlaceFix {
        name: g.name,
        latitude: g.latitude,
        longitude: g.longitude,
        timezone: g.timezone,
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn mock_geocoding_response() -> serde_json::Value {
        serde_json::json!({
            "results": [{
                "name": "Kisumu",
                "latitude": -0.1022,
                "longitude": 34.7617,
                "country": "Kenya",
                "admin1": "Kisumu County"
            }]
        })
    }

    #[tokio::test]
    async fn geocodes_city_name() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(mock_geocoding_response()))
            .mount(&server)
            .await;

        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        let loc = geocoder.geocode("Kisumu").await.unwrap();

        assert_eq!(loc.name, "Kisumu, Kenya");
        assert!((loc.latitude - (-0.1022)).abs() < 0.001);
        assert!((loc.longitude - 34.7617).abs() < 0.001);
        assert_eq!(loc.country, "Kenya");
    }

    /// Answers searches for `name` with `results`; any other search finds nothing.
    async fn finds(server: &MockServer, name: &str, results: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .and(query_param("name", name))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "results": results })),
            )
            .with_priority(1)
            .mount(server)
            .await;
    }

    async fn otherwise_nothing() -> (MockServer, Geocoder) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .with_priority(9)
            .mount(&server)
            .await;
        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        (server, geocoder)
    }

    fn westlands() -> serde_json::Value {
        serde_json::json!([
            {"name": "Westlands", "latitude": 18.0, "longitude": -77.5,
             "country": "Jamaica", "country_code": "JM", "admin1": "Manchester"},
            {"name": "Westlands", "latitude": -1.2676, "longitude": 36.8108,
             "country": "Kenya", "country_code": "KE", "admin1": "Nairobi County"}
        ])
    }

    #[tokio::test]
    async fn a_name_with_its_region_finds_the_one_there_not_the_first_namesake() {
        let (server, geocoder) = otherwise_nothing().await;
        finds(&server, "Westlands", westlands()).await;
        for said in [
            "Westlands, Nairobi",
            "Westlands, Nairobi County, Kenya",
            "Westlands, KE",
        ] {
            let found = geocoder.geocode(said).await.unwrap();
            assert_eq!(found.name, "Westlands, Kenya", "{said}");
        }
    }

    #[tokio::test]
    async fn a_town_named_with_its_county_is_found() {
        let (server, geocoder) = otherwise_nothing().await;
        let nairobi = serde_json::json!([{"name": "Nairobi", "latitude": -1.28, "longitude": 36.82,
            "country": "Kenya", "admin1": "Nairobi Area"}]);
        finds(&server, "Nairobi", nairobi).await;
        let found = geocoder.geocode("Nairobi, Nairobi County").await.unwrap();
        assert_eq!(found.name, "Nairobi, Kenya");
    }

    #[tokio::test]
    async fn a_place_not_in_its_region_becomes_the_region_and_never_a_namesake() {
        let (server, geocoder) = otherwise_nothing().await;
        finds(&server, "Westlands", westlands()).await;
        let kisumu = mock_geocoding_response()["results"].clone();
        finds(&server, "Kisumu", kisumu).await;
        let found = geocoder.geocode("Westlands, Kisumu").await.unwrap();
        assert_eq!(found.name, "Kisumu, Kenya");

        // An abbreviation is no place to fall back to, so it is not searched for.
        let refused = geocoder.geocode("Westlands, TX").await.unwrap_err();
        assert!(!format!("{refused:#}").contains("Westlands"), "{refused:#}");
        let asked = server.received_requests().await.unwrap();
        assert!(asked
            .iter()
            .all(|r| r.url.query_pairs().all(|(_, value)| value != "TX")));
    }

    /// "Victoria" alone is a city in Canada first, and Westlands one in Jamaica: neither is where
    /// the person meant.
    #[tokio::test]
    async fn a_wider_part_shared_by_places_apart_is_refused() {
        let (server, geocoder) = otherwise_nothing().await;
        let springfields = serde_json::json!([
            {"name": "Springfield", "latitude": 37.2, "longitude": -93.3,
             "country": "United States", "country_code": "US", "admin1": "Missouri"},
            {"name": "Springfield", "latitude": 39.8, "longitude": -89.6,
             "country": "United States", "country_code": "US", "admin1": "Illinois"}
        ]);
        finds(&server, "Springfield", springfields).await;
        let victorias = serde_json::json!([
            {"name": "Victoria", "latitude": 48.4, "longitude": -123.4,
             "country": "Canada", "country_code": "CA", "admin1": "British Columbia"},
            {"name": "Victoria", "latitude": -4.6, "longitude": 55.5,
             "country": "Seychelles", "country_code": "SC", "admin1": "English River"}
        ]);
        finds(&server, "Victoria", victorias).await;
        finds(&server, "Westlands", westlands()).await;
        for said in [
            "Springfield, Victoria",
            "Sarit Centre, Westlands",
            "Sarit Centre, Springfield",
        ] {
            assert!(geocoder.geocode(said).await.is_err(), "{said}");
        }
        // A further part says which one.
        let found = geocoder
            .geocode("Sarit Centre, Westlands, Nairobi")
            .await
            .unwrap();
        assert_eq!(found.name, "Westlands, Kenya");
    }

    #[tokio::test]
    async fn a_wider_part_listed_twice_in_one_region_is_still_one_place() {
        let (server, geocoder) = otherwise_nothing().await;
        let nairobi = serde_json::json!([
            {"name": "Nairobi", "latitude": -1.28, "longitude": 36.82,
             "country": "Kenya", "admin1": "Nairobi Area"},
            {"name": "Nairobi", "latitude": -1.3, "longitude": 36.8,
             "country": "Kenya", "admin1": "Nairobi County"},
            {"name": "Nairobi Hill", "latitude": 5.0, "longitude": 5.0,
             "country": "Elsewhere", "admin1": "Elsewhere"}
        ]);
        finds(&server, "Nairobi", nairobi).await;
        let found = geocoder.geocode("Sarit Centre, Nairobi").await.unwrap();
        assert_eq!(found.name, "Nairobi, Kenya");
    }

    /// A saved home keeps the name as typed, so its position must be that place's own.
    #[tokio::test]
    async fn an_exact_lookup_never_becomes_the_wider_place() {
        let (server, geocoder) = otherwise_nothing().await;
        finds(&server, "Westlands", westlands()).await;
        let kisumu = mock_geocoding_response()["results"].clone();
        finds(&server, "Kisumu", kisumu).await;
        let refused = geocoder.geocode_exact("Westlands, Kisumu").await;
        assert!(refused.is_err(), "{refused:?}");
        for (said, name) in [
            ("Kisumu", "Kisumu, Kenya"),
            ("Westlands, Nairobi", "Westlands, Kenya"),
        ] {
            let found = geocoder.geocode_exact(said).await.unwrap();
            assert_eq!(found.name, name, "{said}");
        }
    }

    #[tokio::test]
    async fn a_plain_name_makes_one_search() {
        let (server, geocoder) = otherwise_nothing().await;
        assert!(geocoder.geocode("Atlantis").await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn search_asks_for_several_matches_in_one_country_and_keeps_their_codes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .and(query_param("name", "Westlands"))
            .and(query_param("count", "10"))
            .and(query_param("countryCode", "KE"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "name": "Westlands", "latitude": -1.2676, "longitude": 36.8108,
                    "country": "Kenya", "country_code": "KE", "timezone": "Africa/Nairobi"
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        let found = geocoder.search("Westlands", Some("KE"), 10).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Westlands, Kenya");
        assert_eq!(found[0].country_code.as_deref(), Some("KE"));
    }

    #[tokio::test]
    async fn search_without_a_country_sends_none_and_nothing_found_is_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        assert!(geocoder.search("JKIA", None, 10).await.unwrap().is_empty());
        let asked = server.received_requests().await.unwrap();
        assert!(
            !asked[0].url.as_str().contains("countryCode"),
            "{}",
            asked[0].url
        );
    }

    #[tokio::test]
    async fn returns_error_for_empty_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "results": [] })),
            )
            .mount(&server)
            .await;

        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        assert!(geocoder.geocode("xyznonexistent").await.is_err());
    }

    #[tokio::test]
    async fn returns_error_for_null_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let geocoder = Geocoder::with_base_url(reqwest::Client::new(), server.uri());
        assert!(geocoder.geocode("xyznonexistent").await.is_err());
    }
}
