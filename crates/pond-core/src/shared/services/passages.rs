//! Lexical passage ranking: BM25 over candidate texts against a question, an answer-type
//! boost, and reciprocal rank fusion of the two. No model and no I/O, so a tool can choose which
//! part of what it fetched answers the question it was asked.
//!
//! A port of `_terms` and `_bm25` in `experiments/knowledge-tools/kt/variants.py`, of `stem`
//! and `boosted` in `kt/rankers.py`, and of `rrf` in `kt/copies.py`, where the bench measured
//! them. IDF is computed over
//! the candidates given, so words every candidate shares (a page's own title, the search terms
//! themselves) weigh little.

use std::sync::LazyLock;

use regex::Regex;

/// Words too common to tell two passages apart; the prototype's list, unchanged.
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "at", "to", "for", "and", "or", "is", "are", "was", "were",
    "be", "been", "who", "what", "when", "where", "which", "why", "how", "did", "do", "does",
    "about", "tell", "me", "there", "this", "that", "it", "its", "his", "her", "their", "they",
    "he", "she", "with", "from", "by", "as", "into", "most", "mostly", "new",
];

/// Suffixes [`stem`] strips, tried in this order; the first that fits is the only one removed.
const SUFFIXES: &[&str] = &[
    "ations", "ation", "ings", "ing", "edly", "ers", "ies", "ied", "ed", "es", "ly", "er", "s",
];

/// A suffix is stripped only if at least this many characters remain.
const MIN_STEM_CHARS: usize = 3;

/// After stripping, a stem is cut to this many characters.
const STEM_CHARS: usize = 5;

/// A stem longer than this loses a trailing `e`, so "close" meets "closing"; "time" keeps it.
const KEEPS_TRAILING_E_UP_TO: usize = 4;

/// BM25 term-frequency saturation.
const K1: f64 = 1.2;

/// BM25 length normalisation: 0 ignores passage length, 1 normalises fully.
const B: f64 = 0.75;

/// Reciprocal rank fusion's constant: how little a first place outweighs a second.
const RRF_K: f64 = 60.0;

/// The words a title in capitals leaves small, so they do not show that a capital marks a name.
/// The particles inside names ("Dar es Salaam") are here too. "is" and Swahili's "wa" are not: they
/// are often the only small words of a question that does ask about a name.
const SMALL_IN_TITLES: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "at", "to", "for", "and", "or", "from", "by", "with", "as",
    "into", "near", "via", "vs", "per", "between", "over", "under", "after", "before", "during",
    "without", "than", "but", "nor", "es", "de", "del", "el", "al", "van", "von", "bin",
];

/// Capitalised words a page may say otherwise and still answer: a day it writes "Sun", a title it
/// leaves out, a language it names as a people, a country it gives by initials, a word of a
/// headline, and what a Swahili question calls these when the page is in English. Folded, and
/// singular: [`is_not_a_name`] covers the plurals.
const NOT_NAMES: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "mon",
    "tue",
    "tues",
    "wed",
    "thu",
    "thur",
    "thurs",
    "fri",
    "sat",
    "sun",
    "jumatatu",
    "jumanne",
    "jumatano",
    "alhamisi",
    "ijumaa",
    "jumamosi",
    "jumapili",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "jan",
    "feb",
    "mar",
    "apr",
    "jun",
    "jul",
    "aug",
    "sep",
    "sept",
    "oct",
    "nov",
    "dec",
    "januari",
    "februari",
    "machi",
    "aprili",
    "juni",
    "julai",
    "agosti",
    "septemba",
    "oktoba",
    "novemba",
    "desemba",
    "disemba",
    "christmas",
    "easter",
    "english",
    "swahili",
    "kiswahili",
    "french",
    "german",
    "spanish",
    "italian",
    "portuguese",
    "arabic",
    "chinese",
    "mandarin",
    "japanese",
    "korean",
    "hindi",
    "russian",
    "dutch",
    "kenyan",
    "ugandan",
    "tanzanian",
    "african",
    "american",
    "british",
    "european",
    "indian",
    "egyptian",
    "ghanaian",
    "sudanese",
    "congolese",
    "brazilian",
    "canadian",
    "iranian",
    "israeli",
    "turkish",
    "marekani",
    "uingereza",
    "ujerumani",
    "ufaransa",
    "uchina",
    "misri",
    "urusi",
    "uhispania",
    "ureno",
    "uholanzi",
    "ugiriki",
    "uturuki",
    "uhindi",
    "united",
    "kingdom",
    "arab",
    "emirates",
    "democratic",
    "republic",
    "president",
    "governor",
    "senator",
    "minister",
    "mayor",
    "doctor",
    "professor",
    "pastor",
    "bishop",
    "reverend",
    "king",
    "queen",
    "prince",
    "princess",
    "rais",
    "gavana",
    "waziri",
    "seneta",
    "mbunge",
    "kaunti",
    "town",
    "city",
    "county",
    "country",
    "province",
    "state",
    "village",
    "estate",
    "road",
    "street",
    "avenue",
    "highway",
    "hotel",
    "hospital",
    "clinic",
    "university",
    "college",
    "school",
    "church",
    "mosque",
    "airport",
    "station",
    "market",
    "mall",
    "supermarket",
    "bank",
    "river",
    "lake",
    "mount",
    "mountain",
    "island",
    "park",
    "north",
    "south",
    "east",
    "west",
    "northern",
    "southern",
    "eastern",
    "western",
    "current",
    "latest",
    "best",
    "price",
    "cost",
    "schedule",
    "timetable",
    "distance",
    "population",
    "goose",
];

/// Written with a full stop that does not end the sentence. "etc" and "no" are left out: they often
/// do end one, and the word opening the next would be taken for a name.
const ABBREVIATIONS: &[&str] = &[
    "dr", "mr", "mrs", "ms", "prof", "hon", "rev", "st", "mt", "sgt", "capt", "gen", "vs", "rd",
    "ave", "jr", "sr",
];

/// A shorter capitalised word is too easily met inside another to say whether it is there, and a
/// shorter word of a text is too often a common one ("may", "per") to be a name less a letter.
const MIN_NAME_CHARS: usize = 4;

/// From this length a name may stand anywhere inside a word of a site's own name.
const NAME_INSIDE_WORD_CHARS: usize = 5;

/// No word this long is a name; it bounds what is quoted back.
const MAX_NAME_CHARS: usize = 40;

/// How many missing names are reported.
const MAX_UNMENTIONED: usize = 2;

/// Appended to a passage [`clip`] had to cut mid-sentence.
const ELLIPSIS: &str = "\u{2026}";

/// What shape of text answers a kind of question: when the question pattern matches, every
/// passage matching the answer pattern gains the top BM25 score. This is retrieval inside a tool
/// the model already chose to call, not routing: it decides which fetched passage to quote,
/// never which tool runs. The pairs are cumulative.
static ANSWER_TYPES: LazyLock<Vec<(Regex, Regex)>> = LazyLock::new(|| {
    [
        (
            r"(?i)\b(what time|when|open|opening|close|closing|hours|leave|leaves|depart|arrive|schedule|timetable)\b",
            r"(?i)\b\d{1,2}([:.]\d{2})?\s?(am|pm)\b|\b\d{1,2}:\d{2}\b",
        ),
        (
            r"(?i)\b(how much|price|cost|costs|fee|fare|rate|exchange)\b",
            r"(?i)(ksh|kes|usd|\$|£|€|shillings?)\s?\d|\d[\d,]*(\.\d+)?\s?(ksh|shillings?|percent|%)|\d+\.\d{2}\b",
        ),
        (
            r"(?i)\b(when|date|year|day)\b",
            r"(?i)\b(1[89]|20)\d{2}\b|\b\d{1,2} (january|february|march|april|may|june|july|august|september|october|november|december)\b",
        ),
        (
            r"(?i)\b(how many|how far|how long|percent|rate|distance|length)\b",
            r"\d",
        ),
    ]
    .into_iter()
    .map(|(question, answer)| {
        (
            Regex::new(question).expect("answer-type question pattern"),
            Regex::new(answer).expect("answer-type answer pattern"),
        )
    })
    .collect()
});

/// One candidate's score. `index` is its position in the slice given to [`rank`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ranked {
    pub index: usize,
    pub score: f64,
}

/// Every candidate, best first, by reciprocal rank fusion of plain BM25 and the answer-type
/// boosted score: a passage both rankings place high beats one only the boost lifts. Equal
/// scores keep candidate order; a candidate neither ranking scored has score 0, so a question
/// with no content words and no answer type leaves the candidates' own order.
pub fn rank<S: AsRef<str>>(question: &str, candidates: &[S]) -> Vec<Ranked> {
    let plain = plain_scores(question, candidates);
    let boosted = with_answer_types(question, candidates, plain.clone());
    let mut ranked: Vec<Ranked> = fuse(&[&plain, &boosted])
        .into_iter()
        .enumerate()
        .map(|(index, score)| Ranked { index, score })
        .collect();
    // Stable, so ties stay in candidate order.
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
    ranked
}

/// Each candidate's score, in candidate order: BM25, then the answer-type boost.
pub fn scores<S: AsRef<str>>(question: &str, candidates: &[S]) -> Vec<f64> {
    with_answer_types(question, candidates, plain_scores(question, candidates))
}

/// Each candidate's BM25 score alone, in candidate order.
pub fn plain_scores<S: AsRef<str>>(question: &str, candidates: &[S]) -> Vec<f64> {
    let query = query_stems(question);
    if query.is_empty() {
        return vec![0.0; candidates.len()];
    }
    let units: Vec<Vec<String>> = candidates
        .iter()
        .map(|c| terms(c.as_ref()).iter().map(|t| stem(t)).collect())
        .collect();
    bm25(&units, &query)
}

/// `scores` plus the top score for every answer type the question has and the candidate shows.
fn with_answer_types<S: AsRef<str>>(
    question: &str,
    candidates: &[S],
    mut scores: Vec<f64>,
) -> Vec<f64> {
    let max = scores.iter().copied().fold(0.0_f64, f64::max);
    // Every score 0 boosts by 1, as the prototype does.
    let top = if max > 0.0 { max } else { 1.0 };
    for (question_shape, answer_shape) in ANSWER_TYPES.iter() {
        if !question_shape.is_match(question) {
            continue;
        }
        for (score, candidate) in scores.iter_mut().zip(candidates) {
            if answer_shape.is_match(candidate.as_ref()) {
                *score += top;
            }
        }
    }
    scores
}

/// Reciprocal rank fusion: each ranking adds `1 / (RRF_K + rank)` to every candidate it scored
/// above zero (ranks from 1, ties in candidate order). A candidate no ranking scored stays at 0.
fn fuse(rankings: &[&[f64]]) -> Vec<f64> {
    let n = rankings.first().map_or(0, |r| r.len());
    let mut fused = vec![0.0; n];
    for scores in rankings {
        let mut order: Vec<usize> = (0..n).filter(|&i| scores[i] > 0.0).collect();
        order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
        for (position, index) in order.into_iter().enumerate() {
            fused[index] += 1.0 / (RRF_K + position as f64 + 1.0);
        }
    }
    fused
}

/// The question's distinct stems, in the order they first appear.
pub fn query_stems(question: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for term in terms(question) {
        let s = stem(&term);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Content words: folded to lowercase ASCII, split on anything that is not a letter or digit,
/// stopwords and single characters dropped.
pub fn terms(text: &str) -> Vec<String> {
    fold(text)
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|t| t.len() > 1 && !STOPWORDS.contains(t))
        .map(str::to_string)
        .collect()
}

/// One suffix off (an `ies`/`ied` becomes `y`), a trailing `e` off, then the first
/// [`STEM_CHARS`] characters, so "opening" meets "open", "closing" meets "close" and "studies"
/// meets "studied".
pub fn stem(term: &str) -> String {
    let mut stemmed = term.to_string();
    for suffix in SUFFIXES {
        let Some(base) = term.strip_suffix(suffix) else {
            continue;
        };
        if base.chars().count() < MIN_STEM_CHARS {
            continue;
        }
        stemmed = base.to_string();
        if matches!(*suffix, "ies" | "ied") {
            stemmed.push('y');
        }
        break;
    }
    if stemmed.ends_with('e') && stemmed.chars().count() > KEEPS_TRAILING_E_UP_TO {
        stemmed.pop();
    }
    stemmed.chars().take(STEM_CHARS).collect()
}

/// BM25 score of each unit (a passage's stems) against `query` (distinct stems).
pub fn bm25(units: &[Vec<String>], query: &[String]) -> Vec<f64> {
    let n = units.len() as f64;
    let total: usize = units.iter().map(Vec::len).sum();
    let avg = (total as f64 / units.len().max(1) as f64).max(1.0);
    let idf: Vec<f64> = query
        .iter()
        .map(|term| {
            let df = units.iter().filter(|u| u.contains(term)).count() as f64;
            ((n - df + 0.5) / (df + 0.5) + 1.0).ln()
        })
        .collect();
    units
        .iter()
        .map(|unit| {
            let norm = K1 * ((1.0 - B) + B * unit.len() as f64 / avg);
            query
                .iter()
                .zip(&idf)
                .map(|(term, idf)| {
                    let tf = unit.iter().filter(|t| *t == term).count() as f64;
                    if tf == 0.0 {
                        0.0
                    } else {
                        idf * tf * (K1 + 1.0) / (tf + norm)
                    }
                })
                .sum()
        })
        .collect()
}

/// `text` cut to at most `max_bytes`: at the last sentence or clause end past half the budget,
/// else at a character boundary with an ellipsis. Never longer than `max_bytes`.
pub fn clip(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let cut = prefix_within(text, max_bytes);
    let stop = [". ", "; "]
        .iter()
        .filter_map(|sep| cut.rfind(sep))
        .max()
        .filter(|&at| at > max_bytes / 2);
    if let Some(at) = stop {
        return cut.get(..=at).unwrap_or(cut).to_string();
    }
    let room = max_bytes.saturating_sub(ELLIPSIS.len());
    let mut out = prefix_within(text, room).trim_end().to_string();
    out.push_str(ELLIPSIS);
    out
}

/// The longest prefix of `text` within `max_bytes` that ends on a character boundary.
fn prefix_within(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

/// The names in `question` that none of `texts` holds, at most two, spelled as asked. BM25 scores
/// each word alone, so a passage about a similar name ranks well on the question's other words;
/// this is how the asker learns the name itself was never there.
///
/// A name is a capitalised word that does not open its sentence, other than [`NOT_NAMES`]. A
/// question whose capitals mark nothing (all lower case, or a title in capitals) reports none. A
/// spelling one letter longer or shorter is the same name; one with a letter changed is another,
/// as Thika and Thiba are. Of words joined without a space ("Thika-bound", "Thika/Kisumu") only the
/// capitalised parts are names.
pub fn unmentioned_names<S: AsRef<str>>(question: &str, texts: &[S]) -> Vec<String> {
    let words: Vec<&str> = question.split_whitespace().collect();
    let capitals_mark_names = words.iter().any(|word| {
        let word = trimmed(word);
        // A capital inside, as in "eCitizen", is a brand's and says nothing of the others.
        word.chars().next().is_some_and(char::is_lowercase)
            && !word.chars().any(char::is_uppercase)
            && !SMALL_IN_TITLES.contains(&word)
    });
    if !capitals_mark_names {
        return Vec::new();
    }
    let read: Vec<ReadText> = texts
        .iter()
        .map(|text| ReadText::of(text.as_ref()))
        .collect();
    let mut missing: Vec<String> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let name = trimmed(word);
        if i == 0 || ends_sentence(words[i - 1]) || !is_name(name) {
            continue;
        }
        if let Some(absent) = absent_part(name, &read) {
            if !missing.iter().any(|seen| seen == absent) {
                missing.push(absent.to_string());
            }
        }
        if missing.len() == MAX_UNMENTIONED {
            break;
        }
    }
    missing
}

/// Whether `a` and `b` are the same words, however accented, capitalised or punctuated.
pub fn same_words(a: &str, b: &str) -> bool {
    tokens(a) == tokens(b)
}

/// One text, as names are looked for in it.
struct ReadText {
    tokens: Vec<String>,
    /// The words of the site's name when the text is an address: a site runs its own together.
    site: Vec<String>,
}

impl ReadText {
    fn of(text: &str) -> Self {
        let site = text
            .split_once("://")
            .filter(|_| !text.contains(char::is_whitespace))
            .and_then(|(_, rest)| rest.split('/').next())
            .map(tokens)
            .unwrap_or_default();
        Self {
            tokens: tokens(text),
            site,
        }
    }

    fn holds(&self, name: &str) -> bool {
        let asked = tokens(name);
        let whole = asked.concat();
        let in_site = |token: &String| {
            if whole.chars().count() >= NAME_INSIDE_WORD_CHARS {
                token.contains(&whole)
            } else {
                token.starts_with(&whole)
            }
        };
        self.tokens
            .iter()
            .any(|token| *token == whole || one_letter_longer_or_shorter(token, &whole))
            // "M-PESA" is Mpesa, but the everyday words "to go" are not Togo. "A-level" was asked
            // for as two words, so the text's "A-level" is it.
            || self.tokens.windows(2).any(|pair| {
                pair.concat() == whole
                    && (asked.len() > 1
                        || !pair.iter().any(|w| STOPWORDS.contains(&w.as_str())))
            })
            || self.site.iter().any(in_site)
    }
}

/// What of `name` no text holds: the name, or of joined ones the first absent part.
fn absent_part<'a>(name: &'a str, read: &[ReadText]) -> Option<&'a str> {
    let held = |name: &str| read.iter().any(|text| text.holds(name));
    if held(name) {
        return None;
    }
    if !name.contains(is_joiner) {
        return Some(name);
    }
    let mut parts = name
        .split(is_joiner)
        .filter(|part| part.chars().count() >= 3)
        .filter(|part| part.chars().next().is_some_and(char::is_uppercase))
        .peekable();
    if parts.peek().is_none() {
        // A hyphenated name of short parts is still one name; "Km/hr" is a unit.
        let hyphenated = name.chars().all(|c| c == '-' || !is_joiner(c));
        return hyphenated.then_some(name);
    }
    parts.find(|part| !is_not_a_name(part) && !held(part))
}

/// Whether the word after `word` opens a sentence.
fn ends_sentence(word: &str) -> bool {
    let Some(before) = word.strip_suffix('.') else {
        return word.ends_with(['?', '!', ':']);
    };
    let before = trimmed(before);
    before.chars().count() != 1 && !ABBREVIATIONS.contains(&fold(before).as_str())
}

/// `word` without the punctuation around it, or a possessive.
fn trimmed(word: &str) -> &str {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    word.strip_suffix("'s")
        .or_else(|| word.strip_suffix("\u{2019}s"))
        .unwrap_or(word)
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{02BC}')
}

/// What people put between two names without a space: "Nairobi-Mombasa", "Nairobi/Mombasa".
fn is_joiner(c: char) -> bool {
    matches!(c, '-' | '\u{2013}' | '\u{2014}' | '/' | '&' | ',')
}

/// Whether `word`, or what it is the plural of, is in [`NOT_NAMES`].
fn is_not_a_name(word: &str) -> bool {
    let word = fold(word);
    let listed = |word: &str| NOT_NAMES.contains(&word);
    listed(&word)
        // Not "Mars", which is no plural of the month "Mar".
        || word
            .strip_suffix('s')
            .is_some_and(|one| one.chars().count() >= MIN_NAME_CHARS && listed(one))
        || word
            .strip_suffix("ies")
            .is_some_and(|stem| listed(&format!("{stem}y")))
}

fn is_name(word: &str) -> bool {
    let letters = word.chars().filter(|c| c.is_alphabetic()).count();
    letters >= MIN_NAME_CHARS
        && word.chars().count() <= MAX_NAME_CHARS
        && word.chars().next().is_some_and(char::is_uppercase)
        && word.chars().any(char::is_lowercase)
        && word
            .chars()
            .all(|c| c.is_alphabetic() || is_combining_mark(c) || is_joiner(c) || is_apostrophe(c))
        && !STOPWORDS.contains(&fold(word).as_str())
        && !is_not_a_name(word)
}

/// `text`'s words, folded, with what an apostrophe divides kept together.
fn tokens(text: &str) -> Vec<String> {
    let joined: String = fold(text).chars().filter(|c| !is_apostrophe(*c)).collect();
    joined
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether one letter added to either word makes the other, both opening alike and the shorter long
/// enough to be a name.
fn one_letter_longer_or_shorter(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    if short.len() < MIN_NAME_CHARS
        || long.len() != short.len() + 1
        || long.first() != short.first()
    {
        return false;
    }
    let same = short.iter().zip(&long).take_while(|(x, y)| x == y).count();
    short[same..] == long[same + 1..]
}

/// Lowercase with Latin diacritics removed, as Unicode NFKD followed by dropping combining marks
/// would leave the letters below, and with the letters NFKD keeps (ø, ł, đ, ı, æ, ß) written as they
/// are typed without them; a table rather than a normalisation dependency.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_combining_mark(c) {
            continue;
        }
        match c {
            'æ' => out.push_str("ae"),
            'ß' => out.push_str("ss"),
            c => out.push(base_letter(c)),
        }
    }
    out
}

/// The combining diacritical marks block, which decomposed input carries its accents in.
fn is_combining_mark(c: char) -> bool {
    ('\u{0300}'..='\u{036F}').contains(&c)
}

/// The base letter of a lowercase precomposed Latin letter, or `c` itself.
fn base_letter(c: char) -> char {
    match c {
        'à'
        | 'á'
        | 'â'
        | 'ã'
        | 'ä'
        | 'å'
        | 'ā'
        | 'ă'
        | 'ą'
        | 'ǎ'
        | 'ª'
        | '\u{1EA0}'..='\u{1EB7}' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | '\u{1EB8}'..='\u{1EC7}' => {
            'e'
        }
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ǐ' | 'ı' | '\u{1EC8}'..='\u{1ECB}' => {
            'i'
        }
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'
        | 'ó'
        | 'ô'
        | 'õ'
        | 'ö'
        | 'ō'
        | 'ŏ'
        | 'ő'
        | 'ǒ'
        | 'ơ'
        | 'º'
        | 'ø'
        | '\u{1ECC}'..='\u{1EE3}' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'ſ' | 'ṣ' => 's',
        'ţ' | 'ť' | 'ț' => 't',
        'ù'
        | 'ú'
        | 'û'
        | 'ü'
        | 'ũ'
        | 'ū'
        | 'ŭ'
        | 'ů'
        | 'ű'
        | 'ų'
        | 'ǔ'
        | 'ư'
        | '\u{1EE4}'..='\u{1EF1}' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' | '\u{1EF2}'..='\u{1EF9}' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// The candidate the boosted score alone puts first; ties go to the earlier one.
    fn first(question: &str, candidates: &[&str]) -> usize {
        let s = scores(question, candidates);
        (0..s.len()).fold(0, |best, i| if s[i] > s[best] { i } else { best })
    }

    #[test]
    fn terms_are_folded_content_words() {
        assert_eq!(
            terms("Who is Ngũgĩ wa Thiong'o?"),
            strings(&["ngugi", "wa", "thiong"]),
            "stopwords and one-letter pieces go, diacritics fold"
        );
        assert_eq!(
            terms("NAIROBI, Kenya: 2024"),
            strings(&["nairobi", "kenya", "2024"])
        );
        // Decomposed input folds the same as precomposed.
        assert_eq!(terms("Ngu\u{0303}gi\u{0303}"), terms("Ngũgĩ"));
        assert!(terms("what is the").is_empty());
    }

    #[test]
    fn opening_meets_open() {
        assert_eq!(stem("opening"), "open");
        assert_eq!(stem("opening"), stem("open"));
        assert_eq!(stem("openings"), stem("open"));
    }

    #[test]
    fn closing_meets_close_and_a_short_word_keeps_its_e() {
        assert_eq!(stem("close"), "clos");
        for word in ["closing", "closes", "closed"] {
            assert_eq!(stem(word), stem("close"), "{word}");
        }
        assert_eq!(stem("time"), "time");
        assert_eq!(stem("larger"), stem("large"));
    }

    #[test]
    fn one_suffix_comes_off_then_the_five_character_cut() {
        assert_eq!(stem("attacked"), "attac");
        assert_eq!(stem("attacks"), stem("attacked"));
        assert_eq!(stem("studies"), "study");
        assert_eq!(stem("studied"), stem("studies"));
        assert_eq!(stem("stations"), stem("station"));
        assert_eq!(stem("hours"), "hour");
        // Too short to lose "es": the next suffix that leaves three characters wins.
        assert_eq!(stem("ties"), "tie");
        assert_eq!(stem("mall"), "mall");
    }

    #[test]
    fn query_stems_are_distinct_and_in_order() {
        assert_eq!(
            query_stems("Marathon winners: which marathons did Kipchoge win?"),
            strings(&["marat", "winn", "kipch", "win"])
        );
    }

    /// Numbers from the prototype's `_bm25` on the same input, run with python3.
    #[test]
    fn bm25_matches_the_prototype() {
        let units = vec![
            strings(&["kipch", "won", "berli", "marat", "2023"]),
            strings(&["kipch", "kenya", "runne", "born", "1984", "kapsi"]),
            strings(&["berli", "city", "germa"]),
        ];
        let q = strings(&["berli", "marat", "won"]);
        let got = bm25(&units, &q);
        let want = [2.362_624_409_031_261_6, 0.0, 0.550_422_501_169_911];
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-12, "got {got:?}, want {want:?}");
        }
    }

    /// Numbers from the prototype's `boosted` on the same input, run with python3.
    #[test]
    fn the_boosted_scores_match_the_prototype() {
        let candidates = [
            "Junction Mall is a shopping centre on Ngong Road in Nairobi.",
            "Opening hours: Monday to Sunday, 9am to 9pm.",
            "The mall opened in 2004 and was expanded in 2019.",
        ];
        let got = scores("What time does Junction Mall open?", &candidates);
        let want = [
            1.358_226_528_070_815_7,
            1.828_230_157_316_551_4,
            1.008_788_277_405_481_5,
        ];
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-12, "got {got:?}, want {want:?}");
        }
    }

    fn plain(question: &str, candidates: &[&str]) -> Vec<f64> {
        plain_scores(question, candidates)
    }

    /// Numbers from the prototype's `rrf` in `kt/copies.py` on the same input, run with python3.
    #[test]
    fn the_fused_ranking_matches_the_prototype() {
        let candidates = [
            "Junction Mall is a shopping centre on Ngong Road in Nairobi.",
            "Opening hours: Monday to Sunday, 9am to 9pm.",
            "The mall opened in 2004 and was expanded in 2019.",
            "Free parking for shoppers.",
        ];
        let ranked = rank("What time does Junction Mall open?", &candidates);
        let got: Vec<(usize, f64)> = ranked.iter().map(|r| (r.index, r.score)).collect();
        let want = [
            (0, 0.032_522_474_881_015_34),
            (1, 0.032_266_458_495_966_696),
            (2, 0.032_002_048_131_080_39),
            (3, 0.0),
        ];
        for ((gi, gs), (wi, ws)) in got.iter().zip(want) {
            assert_eq!(*gi, wi, "{got:?}");
            assert!((gs - ws).abs() < 1e-15, "{got:?}");
        }
    }

    #[test]
    fn fusion_adds_each_rankings_reciprocal_rank() {
        // 0: high in BM25, unboosted; 1: low in BM25, boosted to the top; 2: second in both.
        let plain = [3.0, 1.0, 2.0, 0.0];
        let boosted = [3.0, 4.0, 3.5, 0.0];
        let fused = fuse(&[&plain, &boosted]);
        let expect = |ranks: &[f64]| ranks.iter().map(|r| 1.0 / (RRF_K + r)).sum::<f64>();
        assert!((fused[0] - expect(&[1.0, 3.0])).abs() < 1e-15);
        assert!((fused[1] - expect(&[3.0, 1.0])).abs() < 1e-15);
        assert!((fused[2] - expect(&[2.0, 2.0])).abs() < 1e-15);
        assert_eq!(
            fused[3], 0.0,
            "a candidate neither ranking scored stays out"
        );
    }

    /// Plain BM25 picks the first candidate and the boost picks the second: the pair decides.
    fn the_boost_decides(question: &str, candidates: &[&str; 2]) {
        let plain = plain(question, candidates);
        assert!(plain[0] > plain[1], "BM25 alone must prefer 0: {plain:?}");
        assert_eq!(
            first(question, candidates),
            1,
            "{:?}",
            scores(question, candidates)
        );
    }

    #[test]
    fn the_passage_that_answers_beats_the_one_about_the_topic() {
        let candidates = [
            "Eliud Kipchoge is a Kenyan long-distance runner, born in Kapsisiywa.",
            "Kipchoge won the Berlin Marathon in 2015, 2017, 2018, 2022 and 2023.",
            "Berlin is the capital of Germany.",
        ];
        let ranked = rank("When did Kipchoge win the Berlin marathon?", &candidates);
        assert_eq!(ranked[0].index, 1, "{ranked:?}");
        assert!(ranked[0].score > ranked[1].score);
        assert_eq!(ranked.len(), candidates.len(), "every candidate comes back");
    }

    #[test]
    fn a_time_question_lifts_the_passage_with_a_clock_time() {
        let candidates = [
            "Junction Mall in Nairobi: shops, restaurants and parking at Junction Mall.",
            "The mall opens at 9am daily.",
        ];
        the_boost_decides("What time does Junction Mall open?", &candidates);
        // The same passages for a question of no answer type: BM25 alone decides.
        assert_eq!(first("Where is Junction Mall?", &candidates), 0);
    }

    #[test]
    fn a_price_question_lifts_the_passage_with_an_amount() {
        the_boost_decides(
            "How much is the matatu fare to Westlands?",
            &[
                "Matatu fares to Westlands depend on the matatu and the route to Westlands.",
                "A matatu ride costs KSh 80 off-peak.",
            ],
        );
    }

    #[test]
    fn a_date_question_lifts_the_passage_with_a_year_or_a_date() {
        the_boost_decides(
            "When did Kenya become a republic?",
            &[
                "Kenya, a republic: Kenya became a republic within the Commonwealth.",
                "The republic was declared on 12 December 1964.",
            ],
        );
    }

    #[test]
    fn a_count_question_lifts_the_passage_with_a_number() {
        the_boost_decides(
            "How many people live in Nairobi?",
            &[
                "Nairobi people love Nairobi, and people from all over live in Nairobi.",
                "About 4.4 million people live there.",
            ],
        );
    }

    #[test]
    fn a_length_or_distance_question_lifts_the_passage_with_a_number() {
        the_boost_decides(
            "How long is the railway from Mombasa to Nairobi?",
            &[
                "The railway from Mombasa to Nairobi replaced the old Mombasa to Nairobi railway.",
                "The new line is 472 km long.",
            ],
        );
        the_boost_decides(
            "What is the distance from Mombasa to Nairobi by road?",
            &[
                "Mombasa to Nairobi by road follows the Mombasa Road from Mombasa to Nairobi.",
                "By road it is about 480 km.",
            ],
        );
    }

    #[test]
    fn a_question_with_no_answer_type_gets_no_boost() {
        let candidates = [
            "Safaricom was founded by Michael Joseph.",
            "Founded in 1997.",
        ];
        let question = "Who founded Safaricom?";
        assert_eq!(scores(question, &candidates), plain(question, &candidates));
    }

    #[test]
    fn ties_and_empty_questions_keep_candidate_order() {
        let candidates = ["first passage", "second passage", "third passage"];
        let ranked = rank("what is the", &candidates);
        let order: Vec<usize> = ranked.iter().map(|r| r.index).collect();
        assert_eq!(order, vec![0, 1, 2]);
        assert!(ranked.iter().all(|r| r.score == 0.0));
        assert!(rank::<&str>("anything", &[]).is_empty());
    }

    /// The search that answered "Ndenderu to Kisumu" with Ndiru's distance.
    const NDIRU: &str = "How far is kisumu from Ndiru? 169 Km - Distance from Ndiru to kisumu";

    #[test]
    fn a_name_the_texts_never_hold_is_reported_as_asked() {
        let names = |question: &str, texts: &[&str]| unmentioned_names(question, texts);
        assert_eq!(
            names("distance between Ndenderu and Kisumu", &[NDIRU]),
            ["Ndenderu"]
        );
        assert_eq!(
            names(
                "how far is Ndenderu from Kisumu?",
                &[NDIRU, "Ndenderu, Kiambu County"]
            ),
            [""; 0]
        );
        assert_eq!(
            names("Who is Stanley Otieno?", &["Stanley Atieno"]),
            ["Otieno"]
        );
        assert_eq!(
            names("the road to Thika's market", &["Thiba market"]),
            ["Thika"]
        );
        assert_eq!(
            names("fare from Ndenderu to Kitui or Maralal", &["Kisii"]),
            ["Ndenderu", "Kitui"],
            "two are enough to say so"
        );
    }

    #[test]
    fn another_spelling_of_a_name_is_that_name() {
        for (asked, found) in [
            ("Ngugi", "Ng\u{169}g\u{129} wa Thiong'o"),
            ("Ng'ang'a", "Nganga"),
            ("Mathai", "Wangari Maathai"),
            ("Omar", "Omari Juma"),
            ("Kenyan", "Kenya"),
            ("M-Pesa", "Mpesa"),
            ("Mpesa", "M-PESA"),
            ("Al-Shabaab", "the Shabaab group"),
            ("Kisumu", "https://kisumutimes.co.ke/fares"),
        ] {
            let question = format!("what is new with {asked} today");
            assert!(
                unmentioned_names(&question, &[found]).is_empty(),
                "{asked} / {found}"
            );
        }
    }

    #[test]
    fn capitals_that_mark_no_name_report_nothing() {
        for question in [
            "distance from ndenderu to kisumu",
            "Fastest Route to the Airport",
            "Latest news on the economy",
            "what does NASA do",
            "price of the Fig fruit",
        ] {
            assert!(
                unmentioned_names(question, &["nothing of the kind"]).is_empty(),
                "{question}"
            );
        }
    }

    #[test]
    fn a_longer_name_does_not_stand_for_the_one_asked() {
        for (question, found) in [
            ("the population of Niger", "Nigeria has 220 million people."),
            (
                "the population of Niger",
                "https://en.wikipedia.org/wiki/Nigeria",
            ),
            (
                "how far is Mali from here",
                "Malindi is 120 km north of Mombasa.",
            ),
            (
                "what is the salary of Dr. Otieno",
                "Dr. Atieno earns 300,000.",
            ),
        ] {
            let asked = unmentioned_names(question, &[found]);
            assert_eq!(asked.len(), 1, "{question} against {found}: {asked:?}");
        }
        assert!(
            unmentioned_names("the news of Kisumu", &["https://kisumutimes.co.ke/a"]).is_empty()
        );
    }

    #[test]
    fn a_common_word_does_not_stand_for_a_short_name() {
        for (question, found, asked) in [
            ("who is Mary Otieno", "Otieno may run in 2027", "Mary"),
            (
                "what is the population of Peru",
                "50 per cent of the population",
                "Peru",
            ),
            ("how far is Togo from here", "It is too far to walk", "Togo"),
            ("how far is Togo from here", "a long way to go", "Togo"),
            (
                "how far is Mars from here",
                "Venus is 61 million km away",
                "Mars",
            ),
        ] {
            assert_eq!(
                unmentioned_names(question, &[found]),
                strings(&[asked]),
                "{question} against {found}"
            );
        }
    }

    #[test]
    fn a_name_after_an_abbreviation_does_not_open_a_sentence() {
        for (question, found, asked) in [
            (
                "what was the score of Gor Mahia vs. Shabana",
                "Gor Mahia vs. Kakamega Homeboyz 2-1",
                "Shabana",
            ),
            (
                "is there a chemist on Ngong Rd. Kilimani",
                "Chemists on Ngong Road",
                "Kilimani",
            ),
        ] {
            assert_eq!(
                unmentioned_names(question, &[found]),
                strings(&[asked]),
                "{question}"
            );
        }
    }

    #[test]
    fn a_title_in_capitals_reports_no_word_of_its_own() {
        for (question, found) in [
            (
                "Dar es Salaam to Arusha Bus Departures",
                "Buses from Dar es Salaam to Arusha leave at 6am",
            ),
            (
                "What is the Current Price of Petrol in Kenya",
                "Petrol in Kenya now sells at KSh 180",
            ),
        ] {
            assert_eq!(
                unmentioned_names(question, &[found]),
                strings(&[]),
                "{question}"
            );
        }
    }

    #[test]
    fn a_swahili_question_is_not_held_to_swahili_words_on_english_pages() {
        for (question, found) in [
            ("matokeo ya mechi za Jumapili", "Sunday's results"),
            ("mechi za mwezi wa Januari", "Fixtures, January 2027"),
            (
                "nani ni rais wa Marekani",
                "The president of the United States",
            ),
            ("hali ya hewa Uingereza", "UK weather today"),
            ("mshahara wa Rais Ruto", "Ruto earns KSh 1.4 million"),
        ] {
            assert_eq!(
                unmentioned_names(question, &[found]),
                strings(&[]),
                "{question}"
            );
        }
        assert_eq!(
            unmentioned_names("umbali wa Ndenderu kutoka Kisumu", &[NDIRU]),
            strings(&["Ndenderu"]),
            "a name in a Swahili question is still looked for"
        );
    }

    #[test]
    fn a_word_a_page_may_say_otherwise_is_not_a_name() {
        for (question, found) in [
            ("is it open on Sunday", "Mon - Sun 8am-9pm"),
            ("the fixtures in January", "12 Jan 2027"),
            ("how far is Kiambu Town from here", "Kiambu is 16 km away"),
            ("what did President Ruto say", "Ruto said so"),
            ("the Kiswahili word for water", "maji, in Swahili"),
            ("How To Register on eCitizen", "eCitizen: create an account"),
            ("Fastest Route via Naivasha", "the road by Naivasha"),
            ("is the museum open on Tues", "Tuesday 9am-5pm"),
            ("is the museum open on Thur", "Thursday 9am-5pm"),
            ("is the museum open on Thurs", "Thursday 9am-5pm"),
            ("fixtures on 12 Sept", "12 September 2026"),
            (
                "when are the A-level results out",
                "A-level results are out on 15 August",
            ),
            (
                "what is the top speed of the train in Km/hr",
                "The train runs at 120 km/h",
            ),
            (
                "how many Kenyans have diabetes",
                "the prevalence of diabetes in Kenya is 3.1%",
            ),
            (
                "who is the Egyptian president",
                "Abdel Fattah el-Sisi, President of Egypt",
            ),
            (
                "which Counties border Kiambu",
                "Kiambu County borders Nairobi",
            ),
            (
                "what is the population of the United Kingdom",
                "The UK population is 69 million",
            ),
            ("who leads the United States", "the US president"),
            ("a visa for the United Arab Emirates", "UAE visa fees"),
            (
                "the capital of the Democratic Republic of Congo",
                "Kinshasa, DR Congo",
            ),
        ] {
            assert_eq!(
                unmentioned_names(question, &[found]),
                strings(&[]),
                "{question}"
            );
        }
        assert_eq!(
            unmentioned_names(
                "does President Ruto visit Kiambu Town on Sunday",
                &["Ruto spoke"]
            ),
            strings(&["Kiambu"]),
            "the words passed over use up no place"
        );
    }

    #[test]
    fn a_hyphenated_word_is_its_capitalised_parts() {
        let bound = "where do Thika-bound matatus leave from";
        assert!(unmentioned_names(bound, &["Matatus to Thika leave from Ngara"]).is_empty());
        assert_eq!(
            unmentioned_names(bound, &["Matatus to Thiba"]),
            strings(&["Thika"])
        );
        let fare = "the Nairobi-Mombasa fare";
        assert!(unmentioned_names(fare, &["from Nairobi", "to Mombasa"]).is_empty());
        assert_eq!(
            unmentioned_names(fare, &["from Nairobi"]),
            strings(&["Mombasa"])
        );
        assert!(unmentioned_names("an English-speaking guide", &["a guide"]).is_empty());
    }

    #[test]
    fn names_joined_by_any_mark_are_each_looked_for() {
        for joiner in ["-", "\u{2013}", "\u{2014}", "/", "&", ","] {
            let question = format!("what is the distance Ndenderu{joiner}Kisumu");
            assert_eq!(
                unmentioned_names(&question, &[NDIRU]),
                strings(&["Ndenderu"]),
                "{question}"
            );
            assert!(
                unmentioned_names(&question, &["from Ndenderu", "to Kisumu"]).is_empty(),
                "{question}"
            );
            let days = format!("is the museum open Mon{joiner}Fri");
            assert!(
                unmentioned_names(&days, &["Monday to Friday 9am-5pm"]).is_empty(),
                "{days}"
            );
        }
    }

    #[test]
    fn what_is_quoted_back_is_bounded() {
        let long = format!("a fact of Nde{}ru", "-".repeat(3000));
        assert!(unmentioned_names(&long, &["nothing"]).is_empty());
    }

    #[test]
    fn the_same_words_are_the_same_however_written() {
        assert!(same_words(
            "ngugi wa thiong'o",
            "Ng\u{169}g\u{129} wa Thiong\u{2019}o"
        ));
        assert!(!same_words("stanley", "Stanley Asimov"));
    }

    #[test]
    fn clip_keeps_short_text_whole() {
        assert_eq!(clip("Short.", 100), "Short.");
    }

    #[test]
    fn clip_prefers_a_sentence_end() {
        let text = "The mall opens at nine. It closes at ten on weekdays and later on Fridays.";
        assert_eq!(clip(text, 40), "The mall opens at nine.");
    }

    #[test]
    fn clip_never_exceeds_its_budget_and_never_splits_a_character() {
        let text =
            "Ngũgĩ wa Thiong'o wrote Weep Not, Child, Petals of Blood and Wizard of the Crow";
        for budget in 4..text.len() {
            let out = clip(text, budget);
            assert!(
                out.len() <= budget,
                "{budget}: {out:?} is {} bytes",
                out.len()
            );
        }
        let out = clip(text, 20);
        assert!(out.ends_with(ELLIPSIS), "{out:?}");
    }
}
