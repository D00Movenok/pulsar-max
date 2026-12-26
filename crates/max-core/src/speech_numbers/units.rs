//! Units of measurement shown together with the number they belong to; see
//! docs/superpowers/specs/2026-12-26-number-units-design.md.

use super::Token;

/// What the screen shows and the forms the text carries — the design's table, in its order.
/// «₽» shows as «руб» because the font lacks it.
const TABLE: &[(&str, &[&str])] = &[
    (
        "°C",
        &[
            "°c",
            "°с",
            "℃",
            "градус",
            "градуса",
            "градусов",
            "градусах",
            "градусы",
        ],
    ),
    (
        "°F",
        &["°f", "фаренгейт", "фаренгейта", "фаренгейту", "фаренгейтов"],
    ),
    (
        "%",
        &[
            "%",
            "процент",
            "процента",
            "процентов",
            "процентах",
            "проценты",
        ],
    ),
    ("км/ч", &["км/ч", "км/час", "km/h"]),
    ("м/с", &["м/с", "m/s"]),
    (
        "км",
        &[
            "км",
            "km",
            "километр",
            "километра",
            "километров",
            "километры",
            "километрах",
        ],
    ),
    (
        "м",
        &["м", "m", "метр", "метра", "метров", "метры", "метрах"],
    ),
    (
        "см",
        &[
            "см",
            "cm",
            "сантиметр",
            "сантиметра",
            "сантиметров",
            "сантиметры",
        ],
    ),
    (
        "мм",
        &[
            "мм",
            "mm",
            "миллиметр",
            "миллиметра",
            "миллиметров",
            "миллиметры",
        ],
    ),
    (
        "кг",
        &[
            "кг",
            "kg",
            "килограмм",
            "килограмма",
            "килограммов",
            "килограммы",
        ],
    ),
    ("г", &["г", "g", "грамм", "грамма", "граммов", "граммы"]),
    ("т", &["т", "тонна", "тонны", "тонну", "тонн", "тоннах"]),
    ("л", &["л", "l", "литр", "литра", "литров", "литры"]),
    (
        "мл",
        &[
            "мл",
            "ml",
            "миллилитр",
            "миллилитра",
            "миллилитров",
            "миллилитры",
        ],
    ),
    ("ч", &["ч", "h", "час", "часа", "часов", "часы", "часах"]),
    (
        "мин",
        &["мин", "минута", "минуты", "минуту", "минут", "минутах"],
    ),
    (
        "с",
        &["сек", "секунда", "секунды", "секунду", "секунд", "секундах"],
    ),
    (
        "руб",
        &["руб", "₽", "рубль", "рубля", "рублей", "рубли", "рублях"],
    ),
    (
        "$",
        &[
            "$",
            "usd",
            "доллар",
            "доллара",
            "долларов",
            "доллары",
            "долларах",
        ],
    ),
    ("В", &["вольт", "вольта", "вольты"]),
    ("кВт", &["квт", "киловатт", "киловатта", "киловаттов"]),
    ("Вт", &["вт", "ватт", "ватта", "ватты"]),
    ("А", &["ампер", "ампера", "амперы"]),
    ("лк", &["лк", "люкс", "люкса", "люксов", "люксы"]),
    ("раз", &["раз", "раза"]),
    ("шт", &["шт", "штука", "штуки", "штук", "штуку", "штуках"]),
];

/// The unit written as three words — «километров в час»: what the screen shows, the first
/// word's forms and the last word's forms; the middle one is always «в».
const COMPOUND: &[(&str, &[&str], &[&str])] = &[
    (
        "км/ч",
        &["километр", "километра", "километров"],
        &["час", "часа", "часов"],
    ),
    (
        "м/с",
        &["метр", "метра", "метров"],
        &["секунду", "секунды", "секунд"],
    ),
];

/// The number and the unit glued into one token («88%», «-5°C», «5км»): the digits `literal()`
/// reads and the unit behind them.
pub(super) fn attached(raw: &str) -> Option<(&str, &'static str)> {
    let token = raw.trim_matches(|c: char| {
        !c.is_alphanumeric() && !matches!(c, '-' | '−' | '°' | '℃' | '%' | '$' | '/' | '₽')
    });
    // `[-−]?цифры([.,]цифры)*`: everything behind the matched prefix is the unit's key.
    let mut head = 0;
    let mut digits = 0;
    let mut separator = 0;
    for (offset, c) in token.char_indices() {
        if c.is_ascii_digit() {
            digits += 1;
            head = offset + c.len_utf8();
            separator = 0;
        } else if digits > 0 && separator == 0 && matches!(c, '.' | ',') {
            separator = c.len_utf8();
        } else if digits == 0 && matches!(c, '-' | '−') {
            // The leading sign of the value; a hyphen behind digits ends the prefix.
            continue;
        } else {
            break;
        }
    }
    if digits == 0 {
        return None;
    }
    // «5-м», «21-го»: an ordinal suffix, not a unit — only a letter or a unit sign may follow
    // the digits, whatever the key would drop.
    if !token[head..].starts_with(|c: char| {
        c.is_alphanumeric() || matches!(c, '°' | '℃' | '%' | '$' | '/' | '₽')
    }) {
        return None;
    }
    let unit = single(&key(&token[head..]))?;
    Some((&token[..head], unit))
}

/// The unit standing behind the number in its own tokens and how many tokens it occupies; the
/// compound forms («километров в час», «метров в секунду») are checked first.
pub(super) fn following(tokens: &[Token<'_>], at: usize) -> Option<(&'static str, usize)> {
    if let Some([a, b, c]) = tokens.get(at..at + 3)
        && let Some(unit) = compound(a.word.as_ref(), b.word.as_ref(), c.word.as_ref())
    {
        return Some((unit, 3));
    }
    let unit = single(&key(tokens.get(at)?.raw))?;
    Some((unit, 1))
}

fn compound(first: &str, middle: &str, last: &str) -> Option<&'static str> {
    if middle != "в" {
        return None;
    }
    COMPOUND
        .iter()
        .find(|(_, firsts, lasts)| firsts.contains(&first) && lasts.contains(&last))
        .map(|&(unit, _, _)| unit)
}

/// `3.6` + `°C` → `3.6°C`: only `%`, `°C` and `°F` share the number's line.
pub(super) fn joined(value: &str, unit: &str) -> String {
    if matches!(unit, "%" | "°C" | "°F") {
        format!("{value}{unit}")
    } else {
        format!("{value} {unit}")
    }
}

/// «°C**,» → «°c»: everything but letters, digits and the unit signs drops, in lower case,
/// ё → е. `℃` is a unit sign of its own — the table knows it as a form of «°C».
fn key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '°' | '℃' | '%' | '$' | '/' | '₽'))
        .collect::<String>()
        .to_lowercase()
        .replace('ё', "е")
}

fn single(unit: &str) -> Option<&'static str> {
    TABLE
        .iter()
        .find_map(|&(shows, forms)| forms.contains(&unit).then_some(shows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech_numbers::from_text;

    #[test]
    fn every_form_of_the_table_is_read_behind_a_number() {
        // A form that slipped into two rows would shadow silently: the table is data.
        let mut seen = std::collections::HashSet::new();
        for &(shows, forms) in TABLE {
            for form in forms.iter().copied() {
                assert!(
                    seen.insert(form),
                    "the form {form:?} is in the table twice ({shows})"
                );
                let apart = format!("5 {form}");
                assert_eq!(from_text(&apart), [joined("5", shows)], "{apart}");
                let glued = format!("5{form}");
                assert_eq!(from_text(&glued), [joined("5", shows)], "{glued}");
            }
        }
        for &(shows, firsts, lasts) in COMPOUND {
            // The compound's words are also the single units' forms; a repeat inside the
            // compound alone would shadow.
            let mut words = std::collections::HashSet::new();
            for form in firsts.iter().copied().chain(lasts.iter().copied()) {
                assert!(
                    words.insert(form),
                    "the form {form:?} is in the compound {shows} twice"
                );
            }
            for first in firsts {
                for last in lasts {
                    let text = format!("7 {first} в {last}");
                    assert_eq!(from_text(&text), [joined("7", shows)], "{text}");
                }
            }
        }
        // The spellings of the text, not of the key: upper case, a dot inside the form.
        for (text, expected) in [("5 кВт", "5 кВт"), ("5 сек.", "5 с"), ("5 Вт", "5 Вт")]
        {
            assert_eq!(from_text(text), [expected], "{text}");
        }
    }

    #[test]
    fn an_ordinal_suffix_is_not_a_unit() {
        assert_eq!(from_text("с 5-м по 9-е"), ["5", "9"]);
        assert_eq!(from_text("21-го ноября"), ["21"]);
        // Other dashes and a quote vanish in the key all the same.
        assert_eq!(attached("5\u{2011}м"), None);
        assert_eq!(attached("5'м"), None);
    }
}
