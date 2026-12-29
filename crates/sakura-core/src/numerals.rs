//! Japanese number readings rewritten into Arabic, full-width, and kanji forms.
//!
//! Mozc ships a number rewriter so `にじゅうよんにち` becomes `24日` instead of a
//! lattice of homophones (`二重` + `呼ん`). Sakura otherwise has only dictionary
//! costs, which is why superscript and circled numerals can win.

use sakura_values::Overflow;

use crate::TextSink;

const MAX_VALUE: u32 = 9_999;

/// A number optionally followed by a supported counter, covering a reading prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericSpan {
    pub value: u32,
    pub counter: Option<NumericCounter>,
    pub bytes: usize,
}

/// A spoken coefficient and a written scale, without multiplying beyond
/// the numeric parser's four-digit range. Require an actual unit (#503).
pub(crate) struct ScaledQuantity {
    pub bytes: usize,
    pub scale: &'static str,
    pub unit: &'static str,
    pub explicit_one: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum YearSuffix {
    Lexical,
    Compound(&'static str, &'static str),
    Manufacture,
    CourseLength,
}

/// A composed spoken number together with the unit it counts.
pub(crate) struct CountedQuantity {
    pub bytes: usize,
    pub unit: &'static str,
    /// The unit ends at a word boundary, so it does not start another word.
    pub ends: bool,
}

/// A unit that continues a date as one word (三年 + 間, 十月 + 以降).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CalendarUnit {
    pub reading: &'static str,
    pub surface: &'static str,
    /// Whether the kana alone prove the unit. かん and はん also begin
    /// ordinary words (三日 + 考える), so they have to earn their place.
    pub certain: bool,
}

/// Units after a composed spoken number, longest first.
const SPOKEN_UNITS: [(&str, &str); 21] = [
    ("ふんかん", "分間"),
    ("ぷんかん", "分間"),
    ("びょうかん", "秒間"),
    ("ぱーせんと", "%"),
    ("ぺーじ", "ページ"),
    ("えん", "円"),
    ("にん", "人"),
    ("めい", "名"),
    ("ふん", "分"),
    ("ぷん", "分"),
    ("びょう", "秒"),
    ("かい", "回"),
    ("けん", "件"),
    ("さい", "歳"),
    ("まい", "枚"),
    ("さつ", "冊"),
    ("ほん", "本"),
    ("ぽん", "本"),
    ("てん", "点"),
    ("ど", "度"),
    ("こ", "個"),
];

/// Units that contract the number before them (にじゅっ + ぷん, じゅうはっ + さい).
const CONTRACTING_UNITS: [&str; 9] = [
    "ぷん",
    "ぽん",
    "かい",
    "けん",
    "さい",
    "さつ",
    "こ",
    "ぱーせんと",
    "ぺーじ",
];

/// A course length describes a school, unlike a student's grade.
const SCHOOLS: [&str; 4] = ["だいがく", "たんだい", "せんもんがっこう", "こうこう"];

fn starts_with_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

/// Whether 生 or 製 may end before `after`: a particle, the copula or a suffix.
fn ends_year_noun(after: &str) -> bool {
    has_temporal_counter_boundary(after)
        || (after.starts_with('だ') && !after.starts_with("だい"))
        || starts_with_any(
            after,
            &[
                "なの",
                "なら",
                "らし",
                "かもしれ",
                "より",
                "じゃ",
                "ばかり",
                "しかいな",
                "むけ",
                "たち",
                "よう",
            ],
        )
}

impl NumericSpan {
    /// The unit counted by a composed spoken number (さんじゅっぷん,
    /// はっぴゃくえん). A bare 十, 百 or 千 stays with the dictionary, where
    /// じゅうだい is 重大 and せんさい is 繊細 before it is a number.
    pub(crate) fn counted_quantity(self, reading: &str) -> Option<CountedQuantity> {
        if self.counter.is_some()
            || self.value < 11
            || matches!(self.value, 100 | 1_000)
            // Nobody counts 一十 or 一百; 一汁一菜 begins like that.
            || starts_with_any(reading, &["いちじゅう", "いちひゃく"])
            || !reading.starts_with(|ch: char| ('ぁ'..='ゖ').contains(&ch))
        {
            return None;
        }
        let rest = reading.get(self.bytes..)?;
        let (kana, unit) = SPOKEN_UNITS.into_iter().find(|(kana, _)| {
            // 十五分間隔 is 十五分 + 間隔.
            rest.strip_prefix(kana)
                .is_some_and(|after| !(kana.ends_with("かん") && after.starts_with("かく")))
        })?;
        let after = &rest[kana.len()..];
        let ends = if after.starts_with('ご') {
            // 分後 and 回後 exist; 歳後 is 歳 + 最後 read apart.
            matches!(unit, "分" | "分間" | "秒" | "秒間" | "回")
                || starts_with_any(after, &["ごと", "ごろ"])
        } else {
            has_temporal_counter_boundary(after)
                || starts_with_any(after, &["ずつ", "ぶん", "め", "ある", "あり", "ない"])
                || (after.starts_with('だ') && !after.starts_with("だい"))
        };
        Some(CountedQuantity {
            bytes: self.bytes + kana.len(),
            unit,
            ends,
        })
    }

    /// The units that may continue this date at the end of its span.
    pub(crate) fn calendar_units(self, reading: &str) -> [Option<CalendarUnit>; 2] {
        let unit = |reading, surface, certain| {
            Some(CalendarUnit {
                reading,
                surface,
                certain,
            })
        };
        let Some(counter) = self.counter.filter(|counter| counter.is_calendar()) else {
            return [None, None];
        };
        let rest = &reading[self.bytes..];
        let ends = |after: &str| has_temporal_counter_boundary(after) || after.starts_with('だ');
        if rest.strip_prefix("いこう").is_some_and(ends) {
            return [unit("いこう", "以降", true), None];
        }
        if counter == NumericCounter::Month {
            return [None, None];
        }
        if let Some(after) = rest.strip_prefix("かん") {
            let interval = rest
                .starts_with("かんかく")
                .then(|| unit("かんかく", "間隔", false))
                .flatten();
            // を, の and で end the word, except in 官能, 感電 and 噛んで いる.
            let certain = starts_with_any(after, &["を", "の", "で"])
                && !starts_with_any(after, &["のう", "でん", "でい"]);
            return [interval, unit("かん", "間", certain)];
        }
        if counter == NumericCounter::Day {
            return [None, None];
        }
        if rest.starts_with("はん") {
            return [unit("はん", "半", false), None];
        }
        if let Some(after) = rest.strip_prefix("せい") {
            let school = after.strip_prefix('の').unwrap_or(after);
            if !starts_with_any(school, &SCHOOLS)
                && !after.starts_with("はん")
                && ends_year_noun(after)
            {
                let surface = if self.value < 1_000 { "生" } else { "製" };
                return [unit("せい", surface, true), None];
            }
        }
        [None, None]
    }

    pub(crate) fn scaled_quantity(self, reading: &str) -> Option<ScaledQuantity> {
        if self.counter.is_some()
            || self.value < 10
            || !reading.starts_with(|ch: char| ('ぁ'..='ゖ').contains(&ch))
        {
            return None;
        }
        let rest = reading.get(self.bytes..)?;
        let (tail, scale) = [("まん", "万"), ("おく", "億"), ("ちょう", "兆")]
            .into_iter()
            .find_map(|(kana, scale)| Some((rest.strip_prefix(kana)?, scale)))?;
        let (tail, unit) = [("えん", "円"), ("にん", "人")]
            .into_iter()
            .find_map(|(kana, unit)| Some((tail.strip_prefix(kana)?, unit)))?;
        if !has_temporal_counter_boundary(tail)
            && !tail.starts_with("ずつ")
            && !tail.starts_with("だ")
        {
            return None;
        }
        Some(ScaledQuantity {
            bytes: reading.len() - tail.len(),
            scale,
            unit,
            explicit_one: reading.starts_with("いっせん"),
        })
    }

    /// Only yield 年 to a longer unit at a word boundary (#340).
    pub(crate) fn year_suffix(self, reading: &str) -> Option<YearSuffix> {
        if self.counter != Some(NumericCounter::Year)
            || !reading.starts_with(|ch: char| ch.is_ascii_digit() || matches!(ch, '０'..='９'))
        {
            return None;
        }
        let rest = &reading[self.bytes..];
        if let Some(after) = rest.strip_prefix("せい") {
            let school = after.strip_prefix('の').unwrap_or(after);
            if (1..=12).contains(&self.value)
                && SCHOOLS.iter().any(|name| {
                    school
                        .strip_prefix(name)
                        .is_some_and(|tail| has_temporal_counter_boundary(tail) || tail == "だ")
                })
            {
                return Some(YearSuffix::CourseLength);
            }
            if after.starts_with("はん") || !ends_year_noun(after) {
                return None;
            }
            return match self.value {
                1..=12 => Some(YearSuffix::Lexical),
                1000..=9999 => Some(YearSuffix::Manufacture),
                _ => None,
            };
        }
        // ごと is one suffix, not 後 followed by the particle と.
        if rest.starts_with("ごと") {
            return None;
        }
        for (suffix, kana, surface) in [
            ("かん", "ねんかん", "年間"),
            ("うまれ", "ねんうまれ", "年生まれ"),
        ] {
            if rest
                .strip_prefix(suffix)
                .is_some_and(|tail| has_temporal_counter_boundary(tail) || tail == "だ")
            {
                return Some(YearSuffix::Compound(kana, surface));
            }
        }
        ["ご", "はん", "いない"]
            .iter()
            .any(|suffix| {
                rest.strip_prefix(suffix).is_some_and(|tail| {
                    has_temporal_counter_boundary(tail) || tail == "だ" || tail.starts_with("ぶり")
                })
            })
            .then_some(YearSuffix::Lexical)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericCounter {
    Day,
    Month,
    Year,
    Hour,
    HourDuration,
    HourHalf,
    HourDurationHalf,
    Week,
    WeekDuration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericStyle {
    Arabic,
    FullWidth,
    Kanji,
}

pub const NUMERIC_STYLES: [NumericStyle; 3] = [
    NumericStyle::Arabic,
    NumericStyle::FullWidth,
    NumericStyle::Kanji,
];

const TRADITIONAL_DAYS: [(&str, u32); 13] = [
    ("にじゅうよっか", 24),
    ("じゅうよっか", 14),
    ("ここのか", 9),
    ("ついたち", 1),
    ("とおか", 10),
    ("はつか", 20),
    ("ふつか", 2),
    ("みっか", 3),
    ("よっか", 4),
    ("いつか", 5),
    ("むいか", 6),
    ("なのか", 7),
    ("ようか", 8),
];

// Longest units come first so 時間/週間 are never split after 時/週.
const COUNTERS: [(&str, NumericCounter); 9] = [
    ("じかんはん", NumericCounter::HourDurationHalf),
    ("じはん", NumericCounter::HourHalf),
    ("じかん", NumericCounter::HourDuration),
    ("しゅうかん", NumericCounter::WeekDuration),
    ("しゅう", NumericCounter::Week),
    // 日 as a numeric counter is にち (二十四日, 24日). じつ is only a word
    // ending (先日, 本日, 全日), never "N days".
    ("にち", NumericCounter::Day),
    ("がつ", NumericCounter::Month),
    ("ねん", NumericCounter::Year),
    ("じ", NumericCounter::Hour),
];

const KANJI_DIGITS: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];

impl NumericCounter {
    pub(crate) const fn is_calendar(self) -> bool {
        matches!(self, Self::Day | Self::Month | Self::Year)
    }

    pub(crate) fn reading(self) -> &'static str {
        COUNTERS
            .iter()
            .find(|(_, counter)| *counter == self)
            .unwrap()
            .0
    }

    pub const fn surface(self) -> &'static str {
        match self {
            Self::Day => "日",
            Self::Month => "月",
            Self::Year => "年",
            Self::Hour => "時",
            Self::HourDuration => "時間",
            Self::HourHalf => "時半",
            Self::HourDurationHalf => "時間半",
            Self::Week => "週",
            Self::WeekDuration => "週間",
        }
    }
}

impl NumericStyle {
    pub const fn annotation(self) -> &'static str {
        match self {
            Self::Arabic => "算用数字",
            Self::FullWidth => "全角数字",
            Self::Kanji => "漢数字",
        }
    }

    pub fn write(self, span: NumericSpan, sink: &mut impl TextSink) -> Result<(), Overflow> {
        match self {
            Self::Arabic => write_arabic(span.value, sink)?,
            Self::FullWidth => write_fullwidth(span.value, sink)?,
            Self::Kanji => write_kanji(span.value, sink)?,
        }
        if let Some(counter) = span.counter {
            sink.push_str(counter.surface())?;
        }
        Ok(())
    }
}

/// Longest numeric prefix of `reading`, including an optional supported counter.
pub fn parse_numeric_prefix(reading: &str) -> Option<NumericSpan> {
    if let Some(span) = parse_traditional_day(reading) {
        return Some(span);
    }
    let explicit = parse_ascii_number(reading).or_else(|| parse_fullwidth_number(reading));
    let (value, number_bytes) = explicit.or_else(|| parse_japanese_number(reading))?;
    let rest = reading.get(number_bytes..)?;
    if let Some((counter, counter_bytes)) = parse_counter(rest) {
        // Typed digits already use the numeral-class passthrough followed by
        // the dictionary's counter edge. Preserve that edge's connection IDs
        // (12時半, 2週間後) rather than replacing it with a generic noun.
        if explicit.is_none() || counter.is_calendar() {
            return Some(NumericSpan {
                value,
                counter: Some(counter),
                bytes: number_bytes + counter_bytes,
            });
        }
    }
    Some(NumericSpan {
        value,
        counter: None,
        bytes: number_bytes,
    })
}

pub fn should_emit_numeric_span(span: NumericSpan) -> bool {
    span.counter.is_some() || span.value >= 10
}

/// Surfaces such as `1000日` / `千日` that come from treating `じつ` as a day
/// counter, or from splicing `千` + `日`.
pub fn is_numeric_day_surface(text: &str) -> bool {
    let Some(stem) = text.strip_suffix('日') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    stem.chars().all(is_numeric_stem_char)
}

fn is_numeric_stem_char(character: char) -> bool {
    character.is_ascii_digit()
        || ('０'..='９').contains(&character)
        || matches!(
            character,
            '零' | '一'
                | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
                | ','
                | '、'
        )
}

pub fn is_decorative_numeral_char(character: char) -> bool {
    matches!(
        character,
        '\u{00B2}'
            | '\u{00B3}'
            | '\u{00B9}'
            | '\u{2070}'
            | '\u{2074}'..='\u{2079}'
            | '\u{2460}'..='\u{2473}'
            | '\u{3251}'..='\u{325F}'
            | '\u{32B1}'..='\u{32BF}'
    )
}

fn parse_traditional_day(reading: &str) -> Option<NumericSpan> {
    for (token, value) in TRADITIONAL_DAYS {
        if reading.starts_with(token) {
            return Some(NumericSpan {
                value,
                counter: Some(NumericCounter::Day),
                bytes: token.len(),
            });
        }
    }
    None
}

fn parse_counter(reading: &str) -> Option<(NumericCounter, usize)> {
    for (token, counter) in COUNTERS {
        let Some(rest) = reading.strip_prefix(token) else {
            continue;
        };
        if counter.is_calendar()
            || has_temporal_counter_boundary(rest)
            || (counter == NumericCounter::Hour && starts_with_minutes(rest))
        {
            return Some((counter, token.len()));
        }
    }
    None
}

/// 三十分 and 五分 after an hour: up to three digit words (四, 十 and 五) and 分.
pub(crate) fn starts_with_minutes(reading: &str) -> bool {
    const DIGITS: [&str; 16] = [
        "じゅう",
        "じゅっ",
        "じっ",
        "いち",
        "いっ",
        "に",
        "さん",
        "よん",
        "ご",
        "ろく",
        "ろっ",
        "なな",
        "しち",
        "はち",
        "はっ",
        "きゅう",
    ];
    let mut rest = reading;
    for _ in 0..3 {
        let Some(after) = DIGITS.iter().find_map(|digit| rest.strip_prefix(digit)) else {
            return false;
        };
        if starts_with_any(after, &["ふん", "ぷん"]) {
            return true;
        }
        rest = after;
    }
    false
}

/// New temporal units must end before a particle, a time qualifier or a
/// non-kana boundary. Blind prefix matching would turn 先日 into 千時 + つ
/// and に終了 into 二週 + りょう. Existing calendar recognition is unchanged.
fn has_temporal_counter_boundary(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|first| !('\u{3041}'..='\u{3096}').contains(&first))
        || [
            "から",
            "まで",
            "ころ",
            "ごろ",
            "はん",
            "に",
            "で",
            "は",
            "も",
            "を",
            "と",
            "や",
            "の",
            "が",
            "ご",
            "まえ",
            "あと",
            "いない",
            "いじょう",
            "いか",
            "みまん",
            "おき",
            "ほど",
            "ぐらい",
            "くらい",
            "すぎ",
            "いこう",
            "たつ",
            "たった",
            "まつ",
            "じゅう",
            "かく",
            "かか",
            "かんかく",
        ]
        .iter()
        .any(|ending| rest.starts_with(ending))
}

fn parse_ascii_number(reading: &str) -> Option<(u32, usize)> {
    let mut value = 0u32;
    let mut bytes = 0usize;
    let mut digits = 0u8;
    for character in reading.chars() {
        let Some(digit) = character.to_digit(10) else {
            break;
        };
        if digits == 0 && digit == 0 {
            if reading[character.len_utf8()..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_digit())
            {
                return None;
            }
            return Some((0, character.len_utf8()));
        }
        value = value.checked_mul(10)?.checked_add(digit)?;
        if value > MAX_VALUE {
            return None;
        }
        bytes += character.len_utf8();
        digits += 1;
        if digits == 4 {
            break;
        }
    }
    (digits > 0).then_some((value, bytes))
}

fn parse_fullwidth_number(reading: &str) -> Option<(u32, usize)> {
    let mut value = 0u32;
    let mut bytes = 0usize;
    for character in reading.chars() {
        let Some(digit) = (character as u32).checked_sub('０' as u32) else {
            break;
        };
        if digit > 9 {
            break;
        }
        value = value.checked_mul(10)?.checked_add(digit)?;
        if value > MAX_VALUE {
            return None;
        }
        bytes += character.len_utf8();
    }
    (bytes > 0).then_some((value, bytes))
}

fn parse_japanese_number(reading: &str) -> Option<(u32, usize)> {
    let mut rest = reading;
    let mut total = 0u32;
    let mut consumed = 0usize;
    let mut progressed = false;

    if let Some((value, bytes)) = take_place(rest, &["まん"], 10_000) {
        if value > MAX_VALUE {
            return None;
        }
        total = total.saturating_add(value);
        rest = rest.get(bytes..)?;
        consumed += bytes;
        progressed = true;
    }
    if total > MAX_VALUE {
        return None;
    }
    if let Some((value, bytes)) = take_place(rest, &["せん", "ぜん"], 1_000) {
        total = total.saturating_add(value);
        rest = rest.get(bytes..)?;
        consumed += bytes;
        progressed = true;
    }
    if let Some((value, bytes)) = take_place(
        rest,
        &["ひゃく", "びゃく", "ぴゃく", "ひゃっ", "びゃっ", "ぴゃっ"],
        100,
    ) {
        total = total.saturating_add(value);
        rest = rest.get(bytes..)?;
        consumed += bytes;
        progressed = true;
    }
    if let Some((value, bytes)) = take_place(rest, &["じゅう", "じゅっ", "じっ"], 10) {
        total = total.saturating_add(value);
        rest = rest.get(bytes..)?;
        consumed += bytes;
        progressed = true;
        // 十日間 is 10 + 日間, not 12 followed by ち. 十二着 and 十二丁 keep に,
        // and 千日 and 百日 stay words of their own.
        if rest
            .strip_prefix("にち")
            .is_some_and(|after| !after.starts_with(['ゃ', 'ゅ', 'ょ']))
        {
            return (total <= MAX_VALUE).then_some((total, consumed));
        }
    }
    if let Some((digit, bytes)) = take_ones(rest, false).or_else(|| {
        // Only after a higher place: alone the same kana begin ordinary words.
        (consumed > 0).then(|| take_final_digit(rest)).flatten()
    }) {
        total = total.saturating_add(digit);
        consumed += bytes;
        progressed = true;
    }
    if !progressed || total > MAX_VALUE {
        return None;
    }
    Some((total, consumed))
}

fn take_place(reading: &str, markers: &[&str], place: u32) -> Option<(u32, usize)> {
    let (digit, digit_bytes) = take_ones(reading, true).unwrap_or((1, 0));
    let rest = reading.get(digit_bytes..)?;
    for marker in markers {
        if !rest.starts_with(marker) || !marker_allowed_after(marker, &reading[..digit_bytes]) {
            continue;
        }
        // Contracted tens are licensed by the following weekly counter, not
        // by arbitrary words such as 実験 or 十中八九. A digit before them
        // (にじゅっ, ごひゃっ) also licenses the units that contract.
        let after = &rest[marker.len()..];
        let counted = digit_bytes > 0 && starts_with_any(after, &CONTRACTING_UNITS);
        let licensed = match *marker {
            "じゅっ" => counted || followed_by_week_counter(after),
            "じっ" => followed_by_week_counter(after),
            "ひゃっ" | "びゃっ" | "ぴゃっ" => counted,
            _ => true,
        };
        if !licensed {
            continue;
        }
        let value = digit.checked_mul(place)?;
        return Some((value, digit_bytes + marker.len()));
    }
    None
}

/// Voiced and sokuon place markers are phonologically conditioned allomorphs:
/// `ぜん` and `びゃく` voice only after さん (さんぜん, さんびゃく) or なん, and
/// `ぴゃく` only follows the sokuon digits ろっ and はっ. Without the check a
/// lexical phrase like `しぜんに` (自然に) parses as 4*1000+2 = 4002 (#380).
fn marker_allowed_after(marker: &str, prefix: &str) -> bool {
    match marker {
        "ぜん" | "びゃく" | "びゃっ" => matches!(prefix, "さん" | "なん"),
        "ぴゃく" | "ぴゃっ" => matches!(prefix, "ろっ" | "はっ"),
        _ => true,
    }
}

fn take_ones(reading: &str, in_place: bool) -> Option<(u32, usize)> {
    const DIGITS: [(&str, u32); 18] = [
        ("きゅう", 9),
        ("いち", 1),
        ("いっ", 1),
        ("さん", 3),
        ("よん", 4),
        ("よ", 4),
        ("なな", 7),
        ("しち", 7),
        ("はち", 8),
        ("はっ", 8),
        ("ろく", 6),
        ("ろっ", 6),
        ("ぜろ", 0),
        ("れい", 0),
        ("し", 4),
        ("く", 9),
        ("ご", 5),
        ("に", 2),
    ];
    for (token, value) in DIGITS {
        if !reading.starts_with(token) {
            continue;
        }
        // Four is よ before 年. 余念 lives only in 余念がない and 余念なく.
        if token == "よ"
            && (in_place
                || reading[token.len()..]
                    .strip_prefix("ねん")
                    .is_none_or(|after| starts_with_any(after, &["な", "がな", "のな", "もな"])))
        {
            continue;
        }
        // 三千人 is 3000 + 人, not 3002 followed by ん.
        if token == "に" && reading[token.len()..].starts_with('ん') {
            continue;
        }
        if token == "し" || token == "く" {
            let rest = reading.get(token.len()..).unwrap_or("");
            if !in_place && !followed_by_counter_or_place(rest) {
                continue;
            }
        }
        if matches!(token, "いっ" | "はっ" | "ろっ")
            && !in_place
            && !(matches!(token, "いっ" | "はっ")
                && followed_by_week_counter(&reading[token.len()..]))
        {
            continue;
        }
        return Some((value, token.len()));
    }
    None
}

/// The last digit as it sounds between a higher place and a unit: 十四時,
/// 二十四時間, 十九時, 十四人, 十一回, 十六個, 十八歳.
fn take_final_digit(reading: &str) -> Option<(u32, usize)> {
    let is_time =
        |after: &str| parse_counter(after).is_some_and(|(counter, _)| !counter.is_calendar());
    if reading
        .strip_prefix("よ")
        .is_some_and(|after| starts_with_any(after, &["にん", "えん"]) || is_time(after))
    {
        return Some((4, "よ".len()));
    }
    // 九 is く only before the clock: 十九時, 十九時間.
    if reading
        .strip_prefix("く")
        .is_some_and(|after| after.starts_with('じ') && is_time(after))
    {
        return Some((9, "く".len()));
    }
    [("いっ", 1), ("ろっ", 6), ("はっ", 8)]
        .into_iter()
        .find(|(token, _)| {
            reading
                .strip_prefix(token)
                .is_some_and(|after| starts_with_any(after, &CONTRACTING_UNITS))
        })
        .map(|(token, value)| (value, token.len()))
}

fn followed_by_counter_or_place(rest: &str) -> bool {
    // Preserve the existing guarded し/く aliases. Extending this test to
    // every new unit would manufacture clock readings for lexical 指示.
    COUNTERS.iter().any(|(token, counter)| {
        matches!(
            counter,
            NumericCounter::Day | NumericCounter::Month | NumericCounter::Year
        ) && rest.starts_with(token)
    }) || rest.starts_with("じゅう")
        || rest.starts_with("ひゃく")
        || rest.starts_with("せん")
        || rest.starts_with("まん")
}

fn followed_by_week_counter(rest: &str) -> bool {
    matches!(
        parse_counter(rest),
        Some((NumericCounter::Week | NumericCounter::WeekDuration, _))
    )
}

fn write_arabic(mut value: u32, sink: &mut impl TextSink) -> Result<(), Overflow> {
    let mut digits = [b'0'; 10];
    let mut written = 0usize;
    loop {
        written += 1;
        digits[digits.len() - written] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let text = core::str::from_utf8(&digits[digits.len() - written..]).unwrap_or("");
    sink.push_str(text)
}

fn write_fullwidth(value: u32, sink: &mut impl TextSink) -> Result<(), Overflow> {
    let mut digits = [0u32; 10];
    let mut written = 0usize;
    let mut remaining = value;
    loop {
        digits[written] = remaining % 10;
        written += 1;
        remaining /= 10;
        if remaining == 0 {
            break;
        }
    }
    for index in (0..written).rev() {
        let character = char::from_u32('０' as u32 + digits[index]).unwrap_or('０');
        sink.push(character)?;
    }
    Ok(())
}

fn write_kanji(value: u32, sink: &mut impl TextSink) -> Result<(), Overflow> {
    if value == 0 {
        return sink.push_str(KANJI_DIGITS[0]);
    }
    let thousands = value / 1_000;
    let hundreds = (value / 100) % 10;
    let tens = (value / 10) % 10;
    let ones = value % 10;
    write_kanji_place(sink, thousands, "千")?;
    write_kanji_place(sink, hundreds, "百")?;
    write_kanji_place(sink, tens, "十")?;
    if ones > 0 {
        sink.push_str(KANJI_DIGITS[ones as usize])?;
    }
    Ok(())
}

fn write_kanji_place(sink: &mut impl TextSink, digit: u32, place: &str) -> Result<(), Overflow> {
    if digit == 0 {
        return Ok(());
    }
    if digit > 1 {
        sink.push_str(KANJI_DIGITS[digit as usize])?;
    }
    sink.push_str(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(span: NumericSpan, style: NumericStyle) -> String {
        let mut text = String::new();
        style.write(span, &mut text).expect("fits");
        text
    }

    fn span(reading: &str) -> NumericSpan {
        parse_numeric_prefix(reading).expect(reading)
    }

    #[test]
    fn twenty_four_day_readings_become_calendar_dates() {
        for reading in ["にじゅうよんにち", "にじゅうよっか", "24にち", "２４にち"]
        {
            let parsed = span(reading);
            assert_eq!(parsed.value, 24, "{reading}");
            assert_eq!(parsed.counter, Some(NumericCounter::Day), "{reading}");
            assert_eq!(parsed.bytes, reading.len(), "{reading}");
            assert_eq!(render(parsed, NumericStyle::Arabic), "24日");
            assert_eq!(render(parsed, NumericStyle::FullWidth), "２４日");
            assert_eq!(render(parsed, NumericStyle::Kanji), "二十四日");
        }
    }

    #[test]
    fn traditional_and_arabic_days() {
        assert_eq!(span("ついたち").value, 1);
        assert_eq!(span("ふつか").value, 2);
        assert_eq!(span("よっか").value, 4);
        assert_eq!(span("とおか").value, 10);
        assert_eq!(span("はつか").value, 20);
        assert_eq!(span("4にち").value, 4);
        assert_eq!(span("よんにち").value, 4);
        assert_eq!(span("しがつ").value, 4);
        assert_eq!(span("しがつ").counter, Some(NumericCounter::Month));
    }

    #[test]
    fn kana_counter_hours_consume_the_complete_longest_unit() {
        for (reading, arabic, kanji) in [
            ("じゅういちじ", "11時", "十一時"),
            ("じゅうにじ", "12時", "十二時"),
            ("じゅうさんじかん", "13時間", "十三時間"),
            ("じゅういちじはん", "11時半", "十一時半"),
            ("にじかんはん", "2時間半", "二時間半"),
        ] {
            let parsed = span(reading);
            assert_eq!(parsed.bytes, reading.len(), "{reading}");
            assert_eq!(render(parsed, NumericStyle::Arabic), arabic, "{reading}");
            assert_eq!(render(parsed, NumericStyle::Kanji), kanji, "{reading}");
        }
        let prefix = span("じゅういちじから");
        assert_eq!(prefix.bytes, "じゅういちじ".len());
        assert_eq!(render(prefix, NumericStyle::Arabic), "11時");
    }

    #[test]
    fn kana_counter_weeks_consume_the_complete_longest_unit() {
        for (reading, arabic, kanji) in [
            ("にしゅう", "2週", "二週"),
            ("にしゅうかん", "2週間", "二週間"),
            ("さんしゅうかん", "3週間", "三週間"),
            ("いっしゅうかん", "1週間", "一週間"),
            ("はっしゅうかん", "8週間", "八週間"),
            ("じゅっしゅうかん", "10週間", "十週間"),
            ("にじっしゅうかん", "20週間", "二十週間"),
        ] {
            let parsed = span(reading);
            assert_eq!(parsed.bytes, reading.len(), "{reading}");
            assert_eq!(render(parsed, NumericStyle::Arabic), arabic, "{reading}");
            assert_eq!(render(parsed, NumericStyle::Kanji), kanji, "{reading}");
        }
        let prefix = span("にしゅうかんまつ");
        assert_eq!(prefix.bytes, "にしゅうかん".len());
        assert_eq!(render(prefix, NumericStyle::Arabic), "2週間");
    }

    #[test]
    fn kana_counter_extensions_do_not_license_unrelated_number_fragments() {
        for reading in [
            "しじ",
            "いっしょ",
            "はっしん",
            "じっけん",
            "じゅっちゅうはっく",
        ] {
            assert!(parse_numeric_prefix(reading).is_none(), "{reading}");
        }
        for reading in ["ろっしゅうかん", "しぜんに", "ごぜんに"] {
            assert!(
                parse_numeric_prefix(reading).is_none_or(|span| span.bytes < reading.len()),
                "{reading}"
            );
        }
        for reading in ["せんじつ", "さんじゅつ", "ごじょう", "にしゅうりょう"]
        {
            assert!(
                parse_numeric_prefix(reading).is_some_and(|span| span.counter.is_none()),
                "{reading}"
            );
        }
    }

    #[test]
    fn scaled_quantities_keep_the_coefficient_and_unit_boundary() {
        for (reading, value, scale, unit, rest) in [
            ("じゅうまんにん", 10, "万", "人", ""),
            ("にじゅうさんおくえんいじょう", 23, "億", "円", "いじょう"),
            ("いっせんまんえんの", 1000, "万", "円", "の"),
            ("さんびゃくちょうえん", 300, "兆", "円", ""),
        ] {
            let number = span(reading);
            let amount = number.scaled_quantity(reading).unwrap();
            assert_eq!(
                (
                    number.value,
                    amount.scale,
                    amount.unit,
                    &reading[amount.bytes..]
                ),
                (value, scale, unit, rest)
            );
        }
        for reading in [
            "じゅうまん",
            "じゅうまんにんげん",
            "20まんえん",
            "２５おくえん",
            "じゅうねんまんえん",
        ] {
            assert!(
                span(reading).scaled_quantity(reading).is_none(),
                "{reading}"
            );
        }
    }

    #[test]
    fn composed_numbers_take_their_unit_with_its_sound_change() {
        for (reading, value, unit, ends, rest) in [
            ("さんじゅうにん", 30, "人", true, ""),
            ("さんぜんにんの", 3_000, "人", true, "の"),
            ("にじゅっぷんまえ", 20, "分", true, "まえ"),
            ("さんじゅっぷんかん", 30, "分間", true, ""),
            ("じゅうごふんごに", 15, "分", true, "ごに"),
            ("ごひゃっけんいじょう", 500, "件", true, "いじょう"),
            ("さんびゃっかい", 300, "回", true, ""),
            ("はっぴゃくえん", 800, "円", true, ""),
            ("じゅうはっさい", 18, "歳", true, ""),
            ("じゅういっかいめ", 11, "回", true, "め"),
            ("にじゅうろっこ", 26, "個", true, ""),
            ("じゅうよにんで", 14, "人", true, "で"),
            ("じゅうごふんかんかく", 15, "分", true, "かんかく"),
            ("にじゅうよえん", 24, "円", true, ""),
            // The unit may begin 回線 and 最後 instead.
            ("ごじゅうかいせん", 50, "回", false, "せん"),
            ("じゅうごさいご", 15, "歳", false, "ご"),
            ("ごじゅうさいだい", 50, "歳", false, "だい"),
        ] {
            let number = span(reading);
            let quantity = number.counted_quantity(reading).expect(reading);
            assert_eq!(
                (
                    number.value,
                    quantity.unit,
                    quantity.ends,
                    &reading[quantity.bytes..]
                ),
                (value, unit, ends, rest),
                "{reading}"
            );
        }
        for reading in [
            // 重大, 仙台, 百回 and 出庫 belong to the dictionary.
            "じゅうだい",
            "じゅうにん",
            "ひゃくえん",
            "せんさい",
            "いちじゅういっさい",
            "30ぷん",
            "３０にん",
            "さんじゅうねん",
        ] {
            assert!(
                parse_numeric_prefix(reading)
                    .is_none_or(|number| number.counted_quantity(reading).is_none()),
                "{reading}"
            );
        }
        for reading in ["じゅっこ", "じっけん", "ひゃっかい", "はっけん", "いっかい"]
        {
            assert!(parse_numeric_prefix(reading).is_none(), "{reading}");
        }
    }

    #[test]
    fn four_is_yo_before_a_year_and_nine_is_ku_before_the_clock() {
        for (reading, surface) in [
            ("よねん", "4年"),
            ("よねんかん", "4年"),
            ("じゅうよねん", "14年"),
            ("じゅうよじ", "14時"),
            ("にじゅうよじかん", "24時間"),
            ("じゅうくじ", "19時"),
            ("じゅういちじさんじゅっぷん", "11時"),
            ("じゅうにちかん", "10日"),
            ("じゅうににち", "12日"),
            ("じゅうにちゃく", "12"),
            ("じゅうくじかん", "19時間"),
        ] {
            assert_eq!(render(span(reading), NumericStyle::Arabic), surface);
        }
        for reading in [
            "よねんがない",
            "よねんなく",
            "よじ",
            "よじかん",
            "よにん",
            "よむ",
            "くじ",
        ] {
            assert!(parse_numeric_prefix(reading).is_none(), "{reading}");
        }
    }

    #[test]
    fn a_date_names_the_units_that_may_continue_it() {
        let units = |reading: &str| {
            span(reading)
                .calendar_units(reading)
                .into_iter()
                .flatten()
                .map(|unit| (unit.surface, unit.certain))
                .collect::<Vec<_>>()
        };
        for (reading, expected) in [
            ("さんねんかん", vec![("間", false)]),
            ("ここのかかんの", vec![("間", true)]),
            ("みっかかんのう", vec![("間", false)]),
            ("みっかかんかくで", vec![("間隔", false), ("間", false)]),
            ("にねんはん", vec![("半", false)]),
            ("じゅうがついこうは", vec![("以降", true)]),
            ("いちねんせいの", vec![("生", true)]),
            ("にせんねんせい", vec![("製", true)]),
            ("にせんねんせいなので", vec![("製", true)]),
            ("さんねんせいらしい", vec![("生", true)]),
            ("さんねんせいだいひょう", vec![]),
            ("よねんせいだいがく", vec![]),
            ("さんねんせいはんたい", vec![]),
            ("じゅうがつかん", vec![]),
            ("みっかはん", vec![]),
            ("にじかん", vec![]),
        ] {
            assert_eq!(units(reading), expected, "{reading}");
        }
    }

    #[test]
    fn typed_year_suffix_needs_both_boundaries() {
        for reading in [
            "3ねんせいの",
            "3ねんせいなので",
            "3ねんせいらしい",
            "１２ねんはん",
            "7ねんごに",
            "10ねんいない",
        ] {
            assert_eq!(
                span(reading).year_suffix(reading),
                Some(YearSuffix::Lexical),
                "{reading}"
            );
        }
        for (reading, kana, surface) in [
            ("1ねんかんの", "ねんかん", "年間"),
            ("３０ねんかん", "ねんかん", "年間"),
            ("1999ねんうまれ", "ねんうまれ", "年生まれ"),
            ("２００３ねんうまれの", "ねんうまれ", "年生まれ"),
        ] {
            assert_eq!(
                span(reading).year_suffix(reading),
                Some(YearSuffix::Compound(kana, surface)),
                "{reading}"
            );
        }
        for reading in [
            "3ねんせいさん",
            "3ねんごと",
            "3ねん",
            "3ねんせいど",
            "3ねんせいはん",
            "2024ねんせいぞう",
            "2024ねんせいだいに",
            "3ねんかんり",
            "3ねんかんせい",
            "3ねんかんけい",
            "2024ねんうまれつき",
            "にねんかん",
            "にねんご",
        ] {
            assert_eq!(span(reading).year_suffix(reading), None, "{reading}");
        }
        for reading in [
            "２０２４ねんせい",
            "2024ねんせいだった",
            "2024ねんせいなので",
            "2024ねんせいより",
            "2024ねんせいかもしれない",
        ] {
            assert_eq!(
                span(reading).year_suffix(reading),
                Some(YearSuffix::Manufacture),
                "{reading}"
            );
        }
        assert_eq!(
            span("4ねんせいだいがく").year_suffix("4ねんせいだいがく"),
            Some(YearSuffix::CourseLength)
        );
    }

    #[test]
    fn typed_digits_retain_the_dictionary_temporal_counter_boundary() {
        for reading in ["12じはん", "８じごろ", "1じかんはん", "２しゅうかんご"]
        {
            let parsed = span(reading);
            assert_eq!(parsed.counter, None, "{reading}");
            assert!(parsed.bytes < reading.len(), "{reading}");
        }
        assert_eq!(span("12がつ").counter, Some(NumericCounter::Month));
    }

    #[test]
    fn ambiguous_shi_is_not_four_by_itself() {
        assert!(parse_numeric_prefix("し").is_none());
        assert_eq!(span("しにち").value, 4);
        assert_eq!(span("しにち").counter, Some(NumericCounter::Day));
    }

    #[test]
    fn numeric_day_surfaces_are_the_rewriter_forms() {
        assert!(is_numeric_day_surface("1000日"));
        assert!(is_numeric_day_surface("１０００日"));
        assert!(is_numeric_day_surface("千日"));
        assert!(!is_numeric_day_surface("先日"));
        assert!(!is_numeric_day_surface("全日"));
        assert!(!is_numeric_day_surface("本日"));
    }

    #[test]
    fn voiced_place_markers_need_their_conditioned_digits() {
        // #380: ぜん voices only after さん (or なん), びゃく likewise, and
        // ぴゃく only after the sokuon digits ろっ / はっ. Without the check,
        // しぜんに (自然に) parsed as 4*1000+2 = 4002 and the whole-reading
        // numeric candidate dropped every lexical split.
        for reading in [
            "しぜんに",
            "ぜんに",
            "ぜん",
            "よんぜん",
            "ごぜんに",
            "しびゃく",
            "ななびゃく",
            "いっぴゃく",
            "びゃく",
            "ぴゃく",
        ] {
            let parsed = parse_numeric_prefix(reading);
            assert!(
                parsed.is_none_or(|span| span.bytes < reading.len()),
                "{reading} must not fully parse as a number, got {parsed:?}"
            );
        }
        for (reading, value) in [
            ("さんぜん", 3000),
            ("さんびゃく", 300),
            ("ろっぴゃく", 600),
            ("はっぴゃく", 800),
            ("よんせんに", 4002),
            ("いっせん", 1000),
            ("しせん", 4000),
            ("くせん", 9000),
            ("にじゅう", 20),
        ] {
            let span = parse_numeric_prefix(reading).expect(reading);
            assert_eq!(span.value, value, "{reading}");
            assert_eq!(span.bytes, reading.len(), "{reading}");
        }
    }

    #[test]
    fn senjitsu_is_not_a_thousand_days() {
        // 先日 / 全日 are ordinary words. The day counter is にち, never じつ.
        // ぜん cannot open a numeric prefix at all (#380 voiced-marker rule).
        assert!(parse_numeric_prefix("ぜんじつ").is_none());
        let parsed = parse_numeric_prefix("せんじつ").expect("せんじつ");
        assert_eq!(parsed.counter, None);
        assert!(
            parsed.bytes < "せんじつ".len(),
            "せんじつ must not consume the じつ ending as a day count"
        );
    }
}
