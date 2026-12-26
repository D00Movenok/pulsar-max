//! Sequential display of the reply's numbers on the playback's clock, without syncing to
//! individual spoken words.

mod en;
mod ru;
mod units;

use std::borrow::Cow;

pub const HOLD_MS: u32 = 3_000;
/// A shown number never leaves before this much of its own hold has run, even when the next
/// number's moment comes sooner.
pub const MIN_HOLD_MS: u32 = 2_000;
/// The grace the answer's playback gets to report the track's length before the numbers fall
/// back to wall time.
pub const CLOCK_GRACE_MS: u32 = 1_000;

/// A number on screen: the track millisecond it must leave by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shown {
    leave: u32,
}

/// The answer's numbers queue: each number enters at its moment of the speech and holds to the
/// next one's moment (2–3 s); without the track's clock the numbers run by wall time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeechDisplay {
    numbers: Vec<(String, u32)>,
    started: bool,
    next_answer: bool,
    next: usize,
    displayed: String,
    shown: Option<Shown>,
    position: u32,
    /// The last position the player reported, kept on wall time too: a length that comes
    /// late returns the queue to the track's clock where the player is now.
    last_position: u32,
    duration_ms: Option<u32>,
    wall: bool,
}

impl SpeechDisplay {
    /// The reply's text arrived: its numbers wait for the playback's clock.
    pub fn text(&mut self, text: &str) {
        if self.next_answer {
            self.reset_answer();
        }
        if self.numbers.is_empty() {
            self.numbers = from_text_at(text);
        }
    }

    /// The text reached a started queue already on wall time with a number owed: the track's
    /// length may still come — a measured stream gets it after its text — so the dialog gives
    /// the clock its grace once more before the fallback shows.
    pub fn waits_for_length(&self) -> bool {
        self.started && self.wall && self.shown.is_none() && self.next < self.numbers.len()
    }

    pub fn followup(&mut self) {
        self.next_answer = true;
    }

    fn reset_answer(&mut self) {
        // The old number stays on screen until the new answer's first decision — the replacement
        // or its take-off.
        let displayed = std::mem::take(&mut self.displayed);
        *self = Self::default();
        self.displayed = displayed;
    }

    pub fn start(&mut self) {
        if self.next_answer {
            self.reset_answer();
        }
        self.started = true;
    }

    pub fn clear(&mut self) -> Option<String> {
        let changed = !self.displayed.is_empty();
        *self = Self::default();
        changed.then(String::new)
    }

    /// The queue is started and not yet reset by the text of a new answer.
    pub fn started(&self) -> bool {
        self.started
    }

    /// The track's length is known: the numbers follow the player's position.
    pub fn has_duration(&self) -> bool {
        self.duration_ms.is_some()
    }

    /// The player reported the track's length (while the answer plays). One that comes after
    /// the fallback engaged still counts while the fallback has shown nothing: the queue returns
    /// to the track's clock where the player is now. Once a number ran by wall time, it is
    /// ignored.
    pub fn duration(&mut self, ms: u32) {
        if !self.wall || (self.shown.is_none() && self.next == 0) {
            self.wall = false;
            self.duration_ms = Some(ms);
            self.position = self.last_position;
        }
    }

    /// The player's position in the track: remembered, and it decides while the track's clock
    /// runs; before the length, and on wall time, it changes nothing.
    pub fn position(&mut self, ms: u32) -> Option<String> {
        self.last_position = ms;
        if self.duration_ms.is_some() && !self.wall {
            self.position = ms;
            self.decide()
        } else {
            None
        }
    }

    /// The track's clock is lost (no length came in time): the queue falls back to wall time,
    /// where the moments do not matter and the numbers run in turn.
    pub fn clock_lost(&mut self) -> Option<String> {
        if self.duration_ms.is_some() {
            return None;
        }
        self.wall = true;
        self.decide()
    }

    /// The track ended: its length is the last position, and time flows on by `advance`.
    pub fn ended(&mut self) -> Option<String> {
        if let Some(ms) = self.duration_ms {
            self.position = ms;
        }
        self.wall = true;
        self.decide()
    }

    /// Wall time passed; nothing on the track's clock, where the positions rule.
    pub fn advance(&mut self, ms: u32) -> Option<String> {
        if !self.wall {
            return None;
        }
        self.position = self.position.saturating_add(ms);
        self.decide()
    }

    /// Milliseconds until the queue's next change on its own clock: the shown number's
    /// remaining hold on wall time, `0` when a number is owed at once; `None` on the track's
    /// clock, where the positions drive the queue.
    pub fn wake(&self) -> Option<u32> {
        if !self.wall {
            return None;
        }
        match &self.shown {
            Some(shown) => Some(shown.leave.saturating_sub(self.position)),
            None if self.next < self.numbers.len() => Some(0),
            None => None,
        }
    }

    /// One change per call: a shown number whose hold ran out goes (`""`), or the next number
    /// whose moment has come shows; when nothing shows now, the previous answer's number still
    /// on screen goes; `None` when the picture is unchanged.
    fn decide(&mut self) -> Option<String> {
        if !self.started {
            return None;
        }
        match &self.shown {
            Some(shown) if shown.leave > self.position => None,
            Some(_) => {
                self.shown = None;
                self.displayed.clear();
                Some(String::new())
            }
            None => {
                if let Some((text, share)) = self.numbers.get(self.next).cloned() {
                    if !self.wall && self.moment_of(share) > self.position {
                        return self.leave_previous();
                    }
                    self.next += 1;
                    self.shown = Some(Shown {
                        leave: self.hold_end(self.position),
                    });
                    self.displayed.clone_from(&text);
                    return Some(text);
                }
                self.leave_previous()
            }
        }
    }

    /// Nothing shows now: the previous answer's number still on screen goes.
    fn leave_previous(&mut self) -> Option<String> {
        if self.displayed.is_empty() {
            return None;
        }
        self.displayed.clear();
        Some(String::new())
    }

    /// When the number shown at `since` must leave: at the next number's moment, but never
    /// before `MIN_HOLD_MS` and not after `HOLD_MS` of its own; without a next number, a known
    /// length or on wall time — the full hold.
    fn hold_end(&self, since: u32) -> u32 {
        let next = self
            .numbers
            .get(self.next)
            .map_or(u32::MAX, |&(_, share)| self.moment_of(share));
        next.clamp(
            since.saturating_add(MIN_HOLD_MS),
            since.saturating_add(HOLD_MS),
        )
    }

    /// The track millisecond a number with this share enters at; unknown without the length or
    /// on wall time.
    fn moment_of(&self, share: u32) -> u32 {
        match (self.wall, self.duration_ms) {
            (false, Some(ms)) => (u64::from(share) * u64::from(ms) / 10_000)
                .try_into()
                .unwrap_or(u32::MAX),
            _ => u32::MAX,
        }
    }
}

struct Token<'a> {
    raw: &'a str,
    /// The byte offset of `raw` in the input: a number's anchor for its share of the speech.
    offset: usize,
    word: Cow<'a, str>,
    literal: Option<Literal<'a>>,
}

impl<'a> Token<'a> {
    fn new(raw: &'a str, offset: usize) -> Self {
        let word = raw.trim_matches(|c: char| !c.is_alphanumeric());
        let word = if word.chars().any(|c| c.is_uppercase() || c == 'ё') {
            let lower = word.to_lowercase();
            Cow::Owned(if lower.contains('ё') {
                lower.replace('ё', "е")
            } else {
                lower
            })
        } else {
            Cow::Borrowed(word)
        };
        Self {
            raw,
            offset,
            word,
            literal: literal(raw),
        }
    }

    fn boundary(&self) -> bool {
        self.raw
            .chars()
            .rev()
            .take_while(|c| !c.is_alphanumeric())
            .any(|c| ".,;:!?…".contains(c))
    }

    fn literal(&self) -> Option<Literal<'a>> {
        self.literal
    }
}

fn word_at<'a>(tokens: &'a [Token<'_>], i: usize) -> &'a str {
    tokens.get(i).map_or("", |t| t.word.as_ref())
}

fn combine_tens(
    tokens: &[Token<'_>],
    i: usize,
    tens: i32,
    unit: fn(&str) -> Option<i32>,
) -> (i32, usize) {
    if !tokens[i].boundary()
        && let Some(digit @ 1..=9) = unit(word_at(tokens, i + 1))
    {
        (tens + digit, 2)
    } else {
        (tens, 1)
    }
}

#[derive(Clone, Copy)]
struct Clock(u8, u8);

impl std::fmt::Display for Clock {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{:02}:{:02}", self.0, self.1)
    }
}

#[derive(Clone, Copy)]
enum Literal<'a> {
    Scalar { digits: &'a str, negative: bool },
    Clock(Clock),
}

impl Literal<'_> {
    fn as_integer(self) -> Option<u8> {
        match self {
            Self::Scalar {
                digits,
                negative: false,
            } => digits.parse().ok(),
            _ => None,
        }
    }

    fn is_zero(self) -> bool {
        matches!(
            self,
            Self::Scalar {
                digits: "0",
                negative: false
            }
        )
    }

    fn display(self, force_negative: bool) -> String {
        match self {
            Self::Scalar { digits, negative } => {
                let negative = negative || force_negative;
                let mut text = String::with_capacity(digits.len() + usize::from(negative));
                if negative {
                    text.push('-');
                }
                if let Some((whole, fraction)) = digits.split_once(',') {
                    text.push_str(whole);
                    text.push('.');
                    text.push_str(fraction);
                } else {
                    text.push_str(digits);
                }
                text
            }
            Self::Clock(clock) if force_negative => format!("-{clock}"),
            Self::Clock(clock) => clock.to_string(),
        }
    }
}

fn literal(token: &str) -> Option<Literal<'_>> {
    let token = token.trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '−'));
    let token = token
        .strip_suffix("°C")
        .or_else(|| token.strip_suffix("°С"))
        .or_else(|| token.strip_suffix("°F"))
        .unwrap_or(token);
    // A letter prefix is part of a name (COVID-19), not a negative number.
    if !token.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '−')) {
        return None;
    }
    let value = if let Some((digits, suffix)) = token.split_once(['-', '−']) {
        if !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && matches!(
                suffix,
                "го" | "му"
                    | "й"
                    | "я"
                    | "е"
                    | "ый"
                    | "ой"
                    | "ая"
                    | "ое"
                    | "ые"
                    | "х"
                    | "м"
            )
        {
            digits
        } else {
            token
        }
    } else {
        token
    };
    if let Some((h, m)) = value.split_once(':') {
        if !(1..=2).contains(&h.len()) || m.len() != 2 {
            return None;
        }
        let hour = h.parse::<u8>().ok()?;
        let minute = m.parse::<u8>().ok()?;
        return (hour < 24 && minute < 60).then_some(Literal::Clock(Clock(hour, minute)));
    }
    let unsigned = value.strip_prefix(['-', '−']).unwrap_or(value);
    let negative = unsigned.len() != value.len();
    if unsigned.len() + usize::from(negative) > 32 {
        return None;
    }
    let mut parts = unsigned.split(['.', ',']);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(parts.next()?)
        || parts.next().is_some_and(|part| !digits(part))
        || parts.next().is_some()
    {
        return None;
    }
    Some(Literal::Scalar {
        digits: unsigned,
        negative,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Other,
    Number,
    Sign { negative: bool },
    Decimal,
    Scale,
    Bridge,
    Unsupported,
}

type Cardinal = fn(&[Token<'_>], usize) -> Option<(i32, usize)>;
type ClockRecognizer = fn(&[Token<'_>], usize) -> Option<(Clock, usize)>;

struct Grammar {
    kind: fn(&str) -> Kind,
    cardinal: Cardinal,
    clock: ClockRecognizer,
    ignored_one: fn(&[Token<'_>], usize) -> bool,
}

enum Value<'a> {
    Number(i32, bool),
    Literal(Literal<'a>, bool),
    Time(Clock),
    Ignore,
}

impl Value<'_> {
    fn display(self) -> Option<String> {
        Some(match self {
            Self::Number(value, true) => format!("-{value}"),
            Self::Number(value, false) => value.to_string(),
            Self::Literal(value, negative) => value.display(negative),
            Self::Time(clock) => clock.to_string(),
            Self::Ignore => return None,
        })
    }
}

impl Grammar {
    fn recognize<'a>(&self, tokens: &[Token<'a>], i: usize) -> Option<(Value<'a>, usize)> {
        let (negative, start) = match (self.kind)(word_at(tokens, i)) {
            Kind::Sign { negative } if !tokens[i].boundary() => (negative, i + 1),
            _ => (false, i),
        };
        let prefix = start - i;
        if !negative && let Some((clock, len)) = (self.clock)(tokens, start) {
            return Some((Value::Time(clock), prefix + len));
        }
        if let Some((value, len)) = (self.cardinal)(tokens, start) {
            let value = if value == 1 && len == 1 && (self.ignored_one)(tokens, start) {
                Value::Ignore
            } else {
                Value::Number(value, negative)
            };
            Some((value, prefix + len))
        } else if prefix > 0 {
            Some((
                Value::Literal(tokens.get(start)?.literal()?, negative),
                prefix + 1,
            ))
        } else {
            None
        }
    }
}

const GRAMMARS: &[Grammar] = &[ru::GRAMMAR, en::GRAMMAR];

fn kind(token: &Token<'_>) -> Kind {
    if token.literal().is_some() {
        return Kind::Number;
    }
    GRAMMARS
        .iter()
        .map(|grammar| (grammar.kind)(&token.word))
        .find(|&kind| kind != Kind::Other)
        .unwrap_or(Kind::Other)
}

fn component(tokens: &[Token<'_>], i: usize) -> Kind {
    let Some(token) = tokens.get(i) else {
        return Kind::Other;
    };
    let component = kind(token);
    // «One point» can be a score rather than the start of a decimal number.
    if component == Kind::Decimal
        && (token.boundary() || !tokens.get(i + 1).is_some_and(|t| kind(t) == Kind::Number))
    {
        Kind::Other
    } else {
        component
    }
}

fn grouped(left: &Token<'_>, right: &Token<'_>) -> bool {
    left.literal().is_some()
        && matches!(
            right.literal(),
            Some(Literal::Scalar {
                digits,
                negative: false
            }) if digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit())
        )
}

fn numeric_run(tokens: &[Token<'_>], start: usize) -> (usize, bool) {
    let mut previous = component(tokens, start);
    let standalone = |kind| !matches!(kind, Kind::Other | Kind::Bridge);
    if !standalone(previous) {
        return (start + 1, false);
    }
    let unsupported = |kind| matches!(kind, Kind::Decimal | Kind::Scale | Kind::Unsupported);
    let mut reject = unsupported(previous);
    let mut end = start + 1;
    while end < tokens.len() && !tokens[end - 1].boundary() {
        let mut next = component(tokens, end);
        // «One hundred and twenty-five» is one number, «one and two» are two.
        if next == Kind::Bridge && previous == Kind::Scale && !tokens[end].boundary() {
            next = component(tokens, end + 1);
            if standalone(next) {
                end += 1;
            }
        }
        if !standalone(next) {
            break;
        }
        reject |= unsupported(next) || grouped(&tokens[end - 1], &tokens[end]);
        previous = next;
        end += 1;
    }
    (end, reject)
}

/// The unit of the number ending right before `tokens[at]`: glued to its last token, then a word
/// behind it — the word only when no sentence boundary closes the number.
fn unit_at(tokens: &[Token<'_>], at: usize) -> Option<(&'static str, usize)> {
    if let Some((_, unit)) = units::attached(tokens[at - 1].raw) {
        return Some((unit, 0));
    }
    if tokens[at - 1].boundary() {
        return None;
    }
    units::following(tokens, at)
}

/// The speech weight of one character: a letter 1, a digit 5, `%` 9, `°` 14, a pause sign 3, a
/// sentence end 8, a paragraph end 14 — plus the word gap of 1 that every whitespace carries
/// after a non-whitespace character; Markdown markup, brackets and quotes weigh nothing.
fn char_weight(ch: char, after_word: bool) -> u32 {
    if ch.is_whitespace() {
        return if after_word {
            u32::from(ch == '\n') * 14 + 1
        } else {
            0
        };
    }
    if ch.is_alphabetic() {
        return 1;
    }
    if ch.is_ascii_digit() {
        return 5;
    }
    match ch {
        '%' => 9,
        '°' => 14,
        ',' | ';' | ':' | '-' | '–' | '—' => 3,
        '.' | '!' | '?' | '…' => 8,
        _ => 0,
    }
}

/// The text's whitespace-separated tokens with their byte offsets, as `split_whitespace` draws
/// them.
fn tokenize(input: &str) -> impl Iterator<Item = (&str, usize)> + '_ {
    let mut rest = input;
    let mut base = 0;
    std::iter::from_fn(move || {
        let word = rest.trim_start();
        base += rest.len() - word.len();
        rest = word;
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = (&rest[..end], base);
        base += end;
        rest = &rest[end..];
        Some(token)
    })
}

/// Numbers of the reply text, in order, up to 100, with the share of the speech weight that
/// comes before each one's first token, in ten-thousandths; see
/// docs/superpowers/specs/2026-12-26-pairing-code-and-spoken-numbers-design.md and
/// docs/superpowers/specs/2026-12-26-numbers-by-speech-and-roll-design.md.
pub fn from_text_at(input: &str) -> Vec<(String, u32)> {
    let tokens: Vec<_> = tokenize(input)
        .map(|(raw, offset)| Token::new(raw, offset))
        .collect();
    // The speech weight accumulated before each token's first byte, and of the whole text: a
    // number's share is the weight before its anchor over the whole.
    let mut before = vec![0u32; tokens.len()];
    let mut total = 0u32;
    let mut after_word = false;
    let mut anchored = 0;
    for (at, ch) in input.char_indices() {
        while anchored < tokens.len() && tokens[anchored].offset == at {
            before[anchored] = total;
            anchored += 1;
        }
        total += char_weight(ch, after_word);
        after_word = !ch.is_whitespace();
    }
    let share = |i: usize| {
        if total == 0 {
            0
        } else {
            (u64::from(before[i]) * 10_000 / u64::from(total)) as u32
        }
    };
    let mut numbers: Vec<(String, u32)> = Vec::new();
    let mut i = 0;
    let mut checked = 0;
    while i < tokens.len() && numbers.len() < 100 {
        if i >= checked {
            // Discard an unsupported number whole, without emitting a fragment that parses.
            let (end, reject) = numeric_run(&tokens, i);
            checked = end;
            if reject {
                i = end;
                continue;
            }
        }
        if let Some((value, len)) = GRAMMARS
            .iter()
            .find_map(|grammar| grammar.recognize(&tokens, i))
        {
            // A unit belongs to a measured value; a time and the ignored «one moment» take none.
            let measurable = matches!(
                &value,
                Value::Number(..) | Value::Literal(Literal::Scalar { .. }, _)
            );
            let unit = measurable.then(|| unit_at(&tokens, i + len)).flatten();
            let anchor = share(i);
            numbers.extend(value.display().map(|text| {
                (
                    match unit {
                        Some((unit, _)) => units::joined(&text, unit),
                        None => text,
                    },
                    anchor,
                )
            }));
            i += len + unit.map_or(0, |(_, skip)| skip);
        } else if let Some((lit, unit)) = units::attached(tokens[i].raw)
            .and_then(|(text, unit)| literal(text).map(|lit| (lit, unit)))
        {
            // A token that only now becomes a number: digits with a glued unit («5км»). A spoken
            // sign before it is out of reach here («минус 5км» → «5 км»): the grammar takes a
            // sign only together with a literal it knows.
            numbers.push((units::joined(&lit.display(false), unit), share(i)));
            i += 1;
        } else {
            let unit = match tokens[i].literal() {
                Some(Literal::Scalar { .. }) => unit_at(&tokens, i + 1),
                _ => None,
            };
            let anchor = share(i);
            numbers.extend(tokens[i].literal().map(|lit| {
                (
                    match unit {
                        Some((unit, _)) => units::joined(&lit.display(false), unit),
                        None => lit.display(false),
                    },
                    anchor,
                )
            }));
            i += 1 + unit.map_or(0, |(_, skip)| skip);
        }
    }
    numbers
}

/// Numbers of the reply text, in order, up to 100; see
/// docs/superpowers/specs/2026-12-26-pairing-code-and-spoken-numbers-design.md.
pub fn from_text(input: &str) -> Vec<String> {
    from_text_at(input)
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// The reply's time in clock format: in 12h the hour loses its leading zero.
pub fn clock_text(text: String, hour12: bool) -> String {
    let b = text.as_bytes();
    let time =
        b.len() == 5 && b[2] == b':' && [b[0], b[1], b[3], b[4]].iter().all(u8::is_ascii_digit);
    if !hour12 || !time {
        return text;
    }
    let hour = (b[0] - b'0') * 10 + (b[1] - b'0');
    let hour = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour}:{}", &text[3..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognition_regressions() {
        for (text, expected) in [
            ("сто двадцать пять", vec![]),
            ("от пятисот двадцати пяти рублей", vec![]),
            ("1 час 30 минут осталось", vec!["1 ч", "30 мин"]),
            ("10 000 рублей", vec![]),
            ("ноль целых пять десятых", vec![]),
            ("−5 градусов", vec!["-5°C"]),
            ("Сейчас -5°C, ветер 3 м/с", vec!["-5°C", "3 м/с"]),
            ("Сейчас 5°C", vec!["5°C"]),
            ("Таймер на 1 час 30 минут", vec!["1 ч", "30 мин"]),
            ("21-го ноября", vec!["21"]),
            ("COVID-19", vec![]),
            ("один момент, ни одного", vec![]),
            ("двадцать одну минуту", vec!["21 мин"]),
            ("Сейчас двадцать один час ноль пять минут", vec!["21:05"]),
            ("Сейчас 21 час 5 минут.", vec!["21:05"]),
            ("Сейчас плюс девять часов пять минут", vec!["09:05"]),
            (
                "Сейчас минус девять часов пять минут",
                vec!["-9 ч", "5 мин"],
            ),
            ("плюс", vec![]),
            ("Время 9:05.", vec!["09:05"]),
            ("Температура -12,5, потом 7.5.", vec!["-12.5", "7.5"]),
            ("плюс два градуса, минус двадцать три", vec!["2°C", "-23"]),
            ("минус ноль", vec!["-0"]),
            ("5, завтра 6.", vec!["5", "6"]),
            ("123 12-34 1.2.3 -", vec!["123"]),
            ("Одну секунду", vec![]),
            ("одну минутку, сейчас посмотрю", vec![]),
            ("Таймер на 1 секунду", vec!["1 с"]),
            ("minus twenty-one and forty two", vec!["-21", "42"]),
            ("plus sixteen, ninety-nine", vec!["16", "99"]),
            ("one hundred and twenty-five", vec![]),
            ("minus, one hundred and twenty-five; six", vec!["6"]),
            ("one hundred and five and two", vec!["2"]),
            ("two thousand", vec![]),
            ("one point five", vec![]),
            ("one point lead", vec!["1"]),
            ("one moment, one second please, then two", vec!["2"]),
            ("one second remains", vec!["1"]),
            ("1,234", vec!["1.234"]),
            ("двадцать one and twenty два", vec!["20", "1", "20", "2"]),
            ("twenty. Five one-off one-10", vec!["20", "5"]),
            ("It is nine oh five PM", vec!["21:05"]),
            ("The time is 9:05 PM", vec!["21:05"]),
            ("9:05", vec!["09:05"]),
            ("12:05 a.m., 12:05 p.m.", vec!["00:05", "12:05"]),
            ("9:05. PM", vec!["09:05"]),
            ("13 five PM", vec!["13", "5"]),
            ("13, five PM", vec!["13", "17:00"]),
            ("The wait time is two and a half hours", vec!["2"]),
            ("The time is two.", vec!["02:00"]),
            ("The time is two and it's sunny", vec!["02:00"]),
            ("It’s twenty-one zero five", vec!["21:05"]),
            ("The time is nine fifty-nine", vec!["09:59"]),
            ("It's zero o'clock", vec!["00:00"]),
            ("twelve a.m., twelve p.m.", vec!["00:00", "12:00"]),
            ("seven thirty P.M.", vec!["19:30"]),
            ("It's thirteen oh five AM", vec!["13", "5"]),
            ("thirteen zero five a.m.", vec!["13", "0", "5"]),
            ("five hours, nine a.m.", vec!["5", "09:00"]),
            ("It's nine sixty PM", vec!["9", "60"]),
            ("It is nine. Five minutes remain", vec!["9", "5"]),
            ("A timer for nine hours five minutes", vec!["9", "5"]),
            ("It is nine hours five minutes long", vec!["9", "5"]),
            ("The delivery time is two days", vec!["2"]),
            ("The wait time is one moment", vec![]),
            ("one point oh five", vec![]),
            ("one point oh oh five, then two", vec!["2"]),
        ] {
            assert_eq!(from_text(text), expected, "{text}");
        }
        for separator in [".", "!", "?", ",", ";", "…", ".»"] {
            assert_eq!(
                from_text(&format!("двадцать{separator} Пять минут")),
                ["20", "5 мин"]
            );
        }
    }

    #[test]
    fn english_numeric_hours_with_meridiem() {
        for (text, expected) in [
            ("Rain will stop at 2 PM.", &["14:00"][..]),
            ("Chance of rain: 2% PM.", &["2%"]),
            ("It costs $2 PM.", &["2"]),
            ("It costs $ 2 PM.", &["2"]),
            ("Meet at ~2 PM or ≈3 PM.", &["14:00", "15:00"]),
            ("At (2 PM) or “3 PM”.", &["14:00", "15:00"]),
            ("From 12 AM to 12 PM.", &["00:00", "12:00"]),
            ("From 1 a.m. to 11 p.m.", &["01:00", "23:00"]),
            ("At 0 AM, 13 PM or 256 PM.", &["0", "13", "256"]),
            ("At 2. PM, then 3; AM.", &["2", "3"]),
            ("13 2 PM, then 13, 2 PM.", &["13", "2", "13", "14:00"]),
            ("-2 PM, 2.5 PM, 2°F PM or 2.", &["-2", "2.5", "2°F", "2"]),
        ] {
            assert_eq!(from_text(text), expected, "{text}");
        }
    }

    #[test]
    fn extraction_stops_at_one_hundred_values() {
        let reply = format!("{} minus two, then three", "one, ".repeat(99));
        let numbers = from_text(&reply);
        assert_eq!(
            numbers,
            ["1"; 99].into_iter().chain(["-2"]).collect::<Vec<_>>()
        );
    }

    #[test]
    fn units_follow_their_number() {
        for (text, expected) in [
            (
                "температура **3.6 °C**, влажность **88%**, ветер **9.25 км/ч**.",
                &["3.6°C", "88%", "9.25 км/ч"][..],
            ),
            (
                "Температура 21 градус, влажность 60 процентов",
                &["21°C", "60%"][..],
            ),
            ("Сейчас минус 5 градусов", &["-5°C"][..]),
            ("На улице 70°F", &["70°F"][..]),
            (
                "Скорость ветра 5 метров в секунду, видимость 10 километров",
                &["5 м/с", "10 км"][..],
            ),
            ("Давление 746 мм рт. ст.", &["746 мм"][..]),
            ("Таймер на 5 минут или 2 часа", &["5 мин", "2 ч"][..]),
            (
                "Вес 3 килограмма 500 грамм, объём 1,5 литра",
                &["3 кг", "500 г", "1.5 л"][..],
            ),
            ("Цена 250 рублей или 3 доллара", &["250 руб", "3 $"][..]),
            ("5км и 7мм", &["5 км", "7 мм"][..]),
            (
                "Освещённость 300 люкс, мощность 60 ватт",
                &["300 лк", "60 Вт"][..],
            ),
            ("От 3 до 5 градусов", &["3", "5°C"][..]),
            ("Повтори 5 раз", &["5 раз"][..]),
        ] {
            assert_eq!(from_text(text), expected, "{text}");
        }
    }

    #[test]
    fn units_stop_at_the_number_s_boundary() {
        for (text, expected) in [
            ("Температура 5. Завтра 6 процентов", &["5", "6%"][..]),
            ("5, завтра 6.", &["5", "6"][..]),
            ("Температура -12,5, потом 7.5.", &["-12.5", "7.5"][..]),
        ] {
            assert_eq!(from_text(text), expected, "{text}");
        }
    }

    #[test]
    fn units_are_not_taken_from_prepositions_conjunctions_or_english_words() {
        for (text, expected) in [
            ("Напряжение 220 в сети", &["220"][..]),
            ("Двадцать три с половиной", &["23"][..]),
            ("A timer for nine hours five minutes", &["9", "5"][..]),
            ("The wait time is two days", &["2"][..]),
            ("Время 9:05.", &["09:05"][..]),
            ("Сейчас двадцать один час ноль пять минут", &["21:05"][..]),
            ("21-го ноября", &["21"][..]),
            ("COVID-19", &[][..]),
            ("123 12-34 1.2.3 -", &["123"][..]),
            ("2026год", &[][..]),
            ("10 000 рублей", &[][..]),
        ] {
            assert_eq!(from_text(text), expected, "{text}");
        }
    }

    #[test]
    fn clock_text_follows_format() {
        let [russian_time] = from_text("Сейчас двадцать один час ноль пять минут")
            .try_into()
            .unwrap();
        assert_eq!(clock_text(russian_time, false), "21:05");
        let [english_time] = from_text("It is nine oh five PM").try_into().unwrap();
        assert_eq!(clock_text(english_time, true), "9:05");
        assert_eq!(clock_text("00:30".into(), true), "12:30");
        assert_eq!(clock_text("12:00".into(), true), "12:00");
        assert_eq!(clock_text("21:05".into(), false), "21:05");
    }

    #[test]
    fn a_number_shares_the_speech_before_it() {
        // "Сейчас 21 градус, завтра 25": 7 of 45 before «21°C», 35 before «25».
        assert_eq!(
            from_text_at("Сейчас 21 градус, завтра 25"),
            [("21°C".into(), 1555), ("25".into(), 7777)]
        );
        // «Температура 21°C, влажность 60 процентов»: 12 of 71 and 51 of 71.
        assert_eq!(
            from_text_at("Температура 21°C, влажность 60 процентов"),
            [("21°C".into(), 1690), ("60%".into(), 7183)]
        );
        // Markdown weighs nothing; a paragraph end weighs 15; a spoken sign is the number's anchor.
        assert_eq!(
            from_text_at("Ждите **20** секунд"),
            from_text_at("Ждите 20 секунд")
        );
        // A paragraph end weighs 15; a spoken sign is the number's anchor: 60 of 80 before «минус».
        assert_eq!(
            from_text_at("Данные обновлены. Ждите.\n\nСейчас минус 5 градусов"),
            [("-5°C".into(), 7500)]
        );
        assert_eq!(from_text_at(""), []);
    }

    #[test]
    fn a_number_enters_at_its_moment_and_leaves_by_the_next_one() {
        // «Сейчас 21 градус, завтра 25» in a 10 s answer: 1555 ms and 7777 ms.
        let mut d = SpeechDisplay::default();
        d.text("Сейчас 21 градус, завтра 25");
        d.start();
        assert_eq!(d.position(500), None, "no clock yet");
        d.duration(10_000);
        assert_eq!(d.position(1000), None);
        assert_eq!(d.position(1600).as_deref(), Some("21°C"));
        // Wall-time advances do nothing while the track's clock runs.
        assert_eq!(d.advance(3000), None);
        assert_eq!(d.position(3000), None, "held");
        // The next number is far: three seconds, then a pause.
        assert_eq!(d.position(4600).as_deref(), Some(""));
        assert_eq!(d.position(7000), None);
        assert_eq!(d.position(7800).as_deref(), Some("25"));
        assert_eq!(d.wake(), None, "the track still runs");
    }

    #[test]
    fn a_close_next_number_cuts_the_hold_to_two_seconds() {
        // «Температура 21°C, влажность 60 процентов» in 3 s: 507 ms and 2154 ms — «60%» comes
        // 1,6 s after «21°C»: too close for three seconds, so «21°C» stays the minimum two.
        let mut d = SpeechDisplay::default();
        d.text("Температура 21°C, влажность 60 процентов");
        d.start();
        d.duration(3_000);
        assert_eq!(d.position(507).as_deref(), Some("21°C"));
        assert_eq!(d.position(2000), None);
        assert_eq!(d.position(2507).as_deref(), Some(""));
        assert_eq!(d.position(2508).as_deref(), Some("60%"));
    }

    #[test]
    fn the_end_of_the_track_runs_the_rest_by_wall_time() {
        let mut d = SpeechDisplay::default();
        d.text("Сейчас 21 градус, завтра 25");
        d.start();
        d.duration(2_000);
        assert_eq!(d.position(311).as_deref(), Some("21°C"));
        assert_eq!(d.wake(), None);
        // The track ends at 2000: «25» (due at 1555) is still owed three seconds after it.
        // «21°C» entered at 311 and is held to 2311: 311 ms of its hold remain.
        assert_eq!(d.ended(), None);
        assert_eq!(d.wake(), Some(311));
        assert_eq!(d.advance(311).as_deref(), Some(""));
        assert_eq!(d.wake(), Some(0), "«25» is owed and shows on the next tick");
        assert_eq!(d.advance(0).as_deref(), Some("25"));
        assert_eq!(d.wake(), Some(3000));
        assert_eq!(d.advance(2999), None);
        assert_eq!(d.advance(1).as_deref(), Some(""));
        assert_eq!(d.wake(), None);
    }

    #[test]
    fn a_late_length_returns_the_queue_to_the_speech() {
        // A measured stream: the playback begins, the clock is given up, the text and the
        // length come after it.
        let mut d = SpeechDisplay::default();
        d.start();
        assert_eq!(d.position(400), None);
        assert_eq!(d.clock_lost(), None, "no text yet: nothing to show");
        assert!(!d.waits_for_length(), "nothing is owed yet");
        d.text("Сейчас 21 градус, завтра 25");
        assert!(d.waits_for_length(), "the length may still come");
        assert_eq!(
            d.position(700),
            None,
            "wall time still: the position does not decide"
        );
        d.duration(10_000);
        assert!(!d.waits_for_length());
        assert_eq!(d.position(1000), None);
        assert_eq!(
            d.position(1600).as_deref(),
            Some("21°C"),
            "where the player is now"
        );
        assert_eq!(d.position(4600).as_deref(), Some(""));
        assert_eq!(d.position(7800).as_deref(), Some("25"));
        // The fallback that already showed a number keeps the wall clock (see the legacy test).
        let mut d = SpeechDisplay::default();
        d.text("5 6");
        d.start();
        assert_eq!(d.clock_lost().as_deref(), Some("5"));
        d.duration(9_000);
        assert_eq!(d.position(9000), None, "the legacy clock ignores the track");
        assert_eq!(d.wake(), Some(3000));
    }

    #[test]
    fn the_legacy_clock_shows_numbers_in_turn() {
        let mut d = SpeechDisplay::default();
        d.text("5, 6, 7");
        d.start();
        assert_eq!(d.clock_lost().as_deref(), Some("5"));
        assert_eq!(d.wake(), Some(3000));
        assert_eq!(d.advance(3000).as_deref(), Some(""));
        assert_eq!(d.wake(), Some(0));
        assert_eq!(d.advance(0).as_deref(), Some("6"));
        // A late duration changes nothing for this answer.
        d.duration(9_000);
        assert_eq!(d.position(9000), None, "the legacy clock ignores the track");
        assert_eq!(d.wake(), Some(3000), "the legacy clock ignores the track");
        assert_eq!(d.advance(3000).as_deref(), Some(""));
        assert_eq!(d.advance(0).as_deref(), Some("7"));
        assert_eq!(d.advance(3000).as_deref(), Some(""));
        assert_eq!(d.wake(), None);
    }

    #[test]
    fn equal_numbers_in_a_row_each_begin_a_hold() {
        let mut display = SpeechDisplay::default();
        display.text("5 5");
        display.start();
        display.duration(1_000);
        assert_eq!(display.position(0).as_deref(), Some("5"));
        // The same number again is a new hold: the first one leaves, then it enters afresh.
        assert_eq!(display.position(2_000).as_deref(), Some(""));
        assert_eq!(display.position(2_000).as_deref(), Some("5"));
        assert_eq!(
            display.position(4_999),
            None,
            "the equal number holds like any other"
        );
        assert_eq!(display.position(5_000).as_deref(), Some(""));
        assert_eq!(display.position(5_000), None, "the empty text is sent once");

        // A new answer opening on the number already on screen begins a hold too.
        let mut display = SpeechDisplay::default();
        display.text("5 6");
        display.start();
        display.duration(10_000);
        assert_eq!(display.position(0).as_deref(), Some("5"));
        display.followup();
        display.start();
        display.text("5 7");
        display.duration(5_000);
        assert_eq!(display.position(0).as_deref(), Some("5"));
        assert_eq!(
            display.position(100),
            None,
            "a new hold, not the old one running on"
        );
        assert_eq!(display.position(2_727).as_deref(), Some(""));
        assert_eq!(display.position(2_727).as_deref(), Some("7"));
    }

    #[test]
    fn a_late_text_and_a_short_answer_keep_every_number() {
        let mut display = SpeechDisplay::default();
        display.start();
        assert_eq!(display.position(0), None);
        display.text("12 34 56");
        display.duration(8_000);
        assert_eq!(display.position(0).as_deref(), Some("12"));
        // Only the player's clock moves the queue on.
        assert_eq!(display.position(10), None);
        assert_eq!(display.position(2_749).as_deref(), Some(""));
        assert_eq!(display.position(2_749).as_deref(), Some("34"));
        assert_eq!(display.position(5_500).as_deref(), Some(""));
        assert_eq!(display.position(5_500).as_deref(), Some("56"));
        assert_eq!(display.position(8_500).as_deref(), Some(""));
        // The queue is over: a stray position sends nothing, and the old numbers do not reopen.
        assert_eq!(display.position(8_500), None);
        display.text("12 34 56");
        assert_eq!(display.position(8_500), None);
    }

    #[test]
    fn playback_gates_the_text_and_a_cancellation_clears_once() {
        let mut display = SpeechDisplay::default();
        display.text("5");
        display.duration(1_000);
        assert_eq!(display.position(0), None, "nothing plays yet");
        display.start();
        assert_eq!(display.position(0).as_deref(), Some("5"));
        assert_eq!(display.clear().as_deref(), Some(""));
        assert_eq!(display.clear(), None);
        assert_eq!(display.position(0), None);
    }

    #[test]
    fn a_followup_keeps_the_queue_until_the_new_answer() {
        for text_first in [true, false] {
            let mut display = SpeechDisplay::default();
            display.text("12 34");
            display.start();
            display.duration(1_000);
            assert_eq!(display.position(0).as_deref(), Some("12"));
            display.followup();
            // The quiet end of a follow-up turn reads the queue on unless the new answer reset it.
            assert!(display.started());
            assert_eq!(
                display.ended(),
                None,
                "«12» still holds at the end of the track"
            );
            assert_eq!(display.advance(2_000).as_deref(), Some(""));
            assert_eq!(display.advance(0).as_deref(), Some("34"));
            if text_first {
                display.text("7");
                assert!(!display.started());
                assert_eq!(display.advance(0), None, "not started: no number");
                display.start();
            } else {
                display.start();
                display.text("7");
            }
            display.duration(1_000);
            assert_eq!(display.position(0).as_deref(), Some("7"));
        }
    }
}
