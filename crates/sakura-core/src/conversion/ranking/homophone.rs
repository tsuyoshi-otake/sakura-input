//! Local evidence for homophones whose preferred dictionary entry depends
//! on a neighbouring phrase (#537). Keep the cue outside the priced word:
//! merging a verb, its arguments and a conditional into one dictionary
//! entry would lose the boundaries used to edit the conversion.

use crate::numerals::starts_with_minutes;

#[derive(Clone, Copy)]
pub(in crate::conversion) struct HomophoneHint {
    reading: &'static str,
    surface: &'static str,
    cost_delta: i64,
}

fn follows(before: &str, cues: &[&str]) -> bool {
    cues.iter().any(|cue| before.ends_with(cue))
}

fn starts(text: &str, cues: &[&str]) -> bool {
    cues.iter().any(|cue| text.starts_with(cue))
}

impl HomophoneHint {
    /// Check once per reading position, before enumerating the words there.
    /// Adjustments cover the observed split-path differences. They do
    /// not add an entry or remove an alternative.
    pub(in crate::conversion) fn at(before: &str, rest: &str) -> Option<Self> {
        if let Some(hint) = clock_hour(before, rest)
            .or_else(|| short_duration(before, rest))
            .or_else(|| day_after_month(before, rest))
            .or_else(|| adjectival_noun(rest))
            .or_else(|| stray_suffix(before, rest))
        {
            return Some(hint);
        }
        let (reading, surface, discount) = match rest.chars().next()? {
            'き' if before.ends_with('が')
                && !after_garment(before)
                && rest.strip_prefix("きれ").is_some_and(expiry) =>
            {
                // Raise the wrong stem: a discount on 切れ would also beat the
                // collocation 糸が切れる with 意図.
                return Some(Self {
                    reading: "き",
                    surface: "着",
                    cost_delta: 1_900,
                });
            }
            'し' if before.is_empty() && rest.strip_prefix("しつ").is_some_and(quality_context) => {
                ("しつ", "質", 900)
            }
            'う' if before.is_empty()
                && rest
                    .strip_prefix("うまれ")
                    .is_some_and(|tail| starts(tail, &["が", "は", "の", "も"])) =>
            {
                ("うまれ", "生まれ", 300)
            }
            'は' if starts(
                rest,
                &[
                    "はがいたい",
                    "はがいたく",
                    "はがいたか",
                    "はがいたみ",
                    "はがいたむ",
                ],
            ) =>
            {
                ("は", "歯", 400)
            }
            'か' if rest.starts_with("かんかく")
                && (after_measure(before) || follows(before, &["ひろい", "せまい", "ぶんの"])) =>
            {
                ("かんかく", "間隔", 1_000)
            }
            // 五秒間, not 感.
            'か' if before.ends_with("びょう")
                && (rest == "かん" || starts(rest, SPAN_TAILS))
                && after_measure(before) =>
            {
                ("かん", "間", 1_500)
            }
            // 夜十時. After に it is the verb of 事故による.
            'よ' if !before.ends_with('に')
                && rest.strip_prefix("よる").is_some_and(|hour| {
                    hour.starts_with(is_digit)
                        || starts(hour, &["じゅういちじ", "じゅうにじ"])
                        || HOURS.iter().any(|(reading, _)| {
                            hour.strip_prefix(reading)
                                .is_some_and(|tail| after_a_time(tail) || tail.starts_with("はん"))
                        })
                }) =>
            {
                ("よる", "夜", 3_000)
            }
            'ま' if rest.starts_with("まつ") && after_measure(before) => ("まつ", "待つ", 1_500),
            'い' if rest.strip_prefix("いこう").is_some_and(|tail| {
                !starts(
                    tail,
                    &["さぎょう", "けいかく", "する", "し", "さ", "を", "が"],
                )
            }) && after_hour(before) =>
            {
                ("いこう", "以降", 2_000)
            }
            'け' if rest
                .strip_prefix("けんしゅう")
                .is_some_and(|tail| acceptance_context(before, tail)) =>
            {
                ("けんしゅう", "検収", 920)
            }
            'こ' if rest
                .strip_prefix("こうせい")
                .is_some_and(|tail| proofreading_context(before, tail)) =>
            {
                ("こうせい", "校正", 3_600)
            }
            'り' if before.ends_with("りよう")
                && rest
                    .strip_prefix("りょう")
                    .is_some_and(|tail| fee_context(before, tail)) =>
            {
                ("りょう", "料", 260)
            }
            'か' if rest.strip_prefix("かど").is_some_and(|tail| {
                (follows(before, &["つめの", "つぎの", "つくえの", "まがり"])
                    && (tail.is_empty() || starts(tail, &["を", "に", "で", "が", "は", "の"])))
                    || starts(tail, &["をまが", "をみぎにまが", "をひだりにまが"])
            }) =>
            {
                // 角に also competes with the single entry 過度に.
                ("かど", "角", 780)
            }
            'さ' if rest
                .strip_prefix("さいかい")
                .is_some_and(|tail| reunion_context(before, tail)) =>
            {
                ("さいかい", "再会", 370)
            }
            'は' if rest.starts_with("はやい")
                && follows(before, &["そくどが", "そくどの", "はしるのが", "ではしる"]) =>
            {
                ("はやい", "速い", 520)
            }
            'い' if rest.starts_with("いっちゃ") => {
                // 言っ and 行っ cost 0 and 50. A discount cannot overcome
                // the connection gap, so penalize only the conflicting stem.
                let lead = before.strip_suffix("さきに")?;
                let surface = if follows(lead, &["ひとりで", "をおいて"]) {
                    "言っ"
                } else if follows(lead, &["こたえを", "けつまつを", "ひみつを", "けっかを"])
                {
                    "行っ"
                } else {
                    return None;
                };
                return Some(Self {
                    reading: "いっ",
                    surface,
                    cost_delta: 340,
                });
            }
            'お' if before.ends_with("を") && rest.starts_with("おいてさきにいっ") => {
                ("おい", "置い", 820)
            }
            'ぬ' if before.ends_with("いろを") && rest.starts_with("ぬる") => {
                ("ぬる", "塗る", 220)
            }
            'は' if before.ends_with("あしを") && rest.starts_with("はやめ") => {
                ("はやめ", "速め", 1_100)
            }
            'げ' if rest.starts_with("げんこうのこうせいをいらい") => {
                ("げんこう", "原稿", 125)
            }
            'い' if before.ends_with("そつぎょう") && rest.starts_with("いらいのさいかい") => {
                ("いらい", "以来", 490)
            }
            'み' if before.ends_with("かどに") && rest.starts_with("みせが") => {
                ("みせ", "店", 210)
            }
            'か' if rest.starts_with("かえる")
                && follows(before, &["あるいて", "でんしゃで", "とほで"]) =>
            {
                ("かえる", "帰る", 740)
            }
            'や' if rest.starts_with("やめ")
                && before
                    .strip_suffix("ばあいによっては")
                    .is_some_and(|lead| follows(lead, &["つづけず", "むりせず", "むりをせず"])) =>
            {
                ("やめ", "やめ", 1_590)
            }
            'い' if rest
                .strip_prefix("いじょう")
                .is_some_and(|event| fault_context(before, event)) =>
            {
                ("いじょう", "異常", 2_200)
            }
            'ひ' if rest.strip_prefix("ひょう").is_some_and(|tail| {
                follows(before, &["せんきょの", "とうひょうの", "こうほしゃの"])
                    && (tail.is_empty() || starts(tail, &["が", "を", "は", "も", "の", "で"]))
            }) =>
            {
                ("ひょう", "票", 700)
            }
            'い' if rest.strip_prefix("いっかい").is_some_and(|action| {
                starts(
                    action,
                    &["りばーとし", "りばーとす", "りせっとし", "りせっとす"],
                )
            }) =>
            {
                // Spoken instructions. Keep the normal counter ranking for
                // いっかい alone, ordinals and explicit digits.
                ("いっかい", "一回", 1_055)
            }
            'か' if before.ends_with("たんとうのものに")
                && starts(rest, &["かわり", "かわる", "かわっ"]) =>
            {
                ("かわ", "代わ", 1_466)
            }
            'つ' if before.ends_with("じごろに") && starts(rest, &["つき", "つく", "つい"]) => {
                ("つ", "着", 420)
            }
            'き' if before.is_empty() && rest.strip_prefix("きのう").is_some_and(date_context) => {
                ("きのう", "昨日", 200)
            }
            'し' if rest == "しんこく" && follows(before, &["ひくいが", "すくないが"]) => {
                ("しんこく", "深刻", 64)
            }
            'な' if starts(rest, &["なおっ", "なおり", "なおる"]) && after_repair(before) => {
                ("なお", "直", 640)
            }
            'な' if rest.starts_with("なんどもいっ")
                && follows(
                    before,
                    &[
                        "かれに",
                        "かのじょに",
                        "こどもに",
                        "ははに",
                        "ちちに",
                        "せんせいに",
                        "みんなに",
                        "ともだちに",
                        "おなじことを",
                    ],
                ) =>
            {
                ("なんどもいっ", "何度も言っ", 1_020)
            }
            'も' if rest.starts_with("もらってかえ")
                && follows(
                    before,
                    &[
                        "ぱんふれっとを",
                        "しりょうを",
                        "ちらしを",
                        "ちずを",
                        "かたろぐを",
                        "りょうしゅうしょを",
                        "おみやげを",
                        "おかしを",
                        "ぷれぜんとを",
                    ],
                ) =>
            {
                ("もらってかえ", "もらって帰", 640)
            }
            'あ' if rest.starts_with("あいて") && after_opening(before) => {
                ("あい", "開い", 800)
            }
            'あ' if rest.starts_with("あげ") && after_example_count(before) => {
                ("あげ", "挙げ", 820)
            }
            _ => return None,
        };
        Some(Self {
            reading,
            surface,
            cost_delta: -discount,
        })
    }

    pub(in crate::conversion) fn covers(self, bytes: usize) -> bool {
        bytes >= self.reading.len()
    }

    /// Require the same kana continuation after the stem (直り, 直った, ...).
    pub(in crate::conversion) fn adjust(self, span: &str, text: &str, cost: i64) -> i64 {
        if span
            .strip_prefix(self.reading)
            .is_some_and(|tail| text.strip_prefix(self.surface) == Some(tail))
        {
            return cost.saturating_add(self.cost_delta).max(0);
        }
        cost
    }
}

const HOURS: [(&str, &str); 10] = [
    ("いちじ", "一時"),
    ("にじ", "二時"),
    ("さんじ", "三時"),
    ("よじ", "四時"),
    ("ごじ", "五時"),
    ("ろくじ", "六時"),
    ("しちじ", "七時"),
    ("はちじ", "八時"),
    ("くじ", "九時"),
    ("じゅうじ", "十時"),
];

/// A clock hour before a word that only follows a point in time. 五時 loses to
/// 誤字, 三時 to 惨事 and 二時 to 虹 otherwise. Bare hours keep their ranking.
/// に also marks an object (くじに当たる, 惨事に備える), so it proves less.
fn clock_hour(before: &str, rest: &str) -> Option<HomophoneHint> {
    if let Some(hint) = hour_and_a_half(before, rest) {
        return Some(hint);
    }
    let (reading, surface) = HOURS
        .into_iter()
        .find(|(reading, _)| rest.starts_with(reading))?;
    let tail = &rest[reading.len()..];
    // ろくじ ends in くじ, and じゅういちじ in いちじ.
    if (reading == "くじ" && before.ends_with('ろ'))
        || (matches!(reading, "いちじ" | "にじ") && before.ends_with("じゅう"))
    {
        return None;
    }
    // 二時二十分: minutes prove the hour, whatever stands before it.
    if (ends_with_part_of_day(before) && after_a_time(tail)) || starts_with_minutes(tail) {
        return Some(HomophoneHint {
            reading,
            surface,
            cost_delta: -4_600,
        });
    }
    let object = [
        "きづ",
        "きがつ",
        "ちゅうい",
        "そなえ",
        "まきこ",
        "かか",
        "あた",
        // 午後に辞任.
        "ん",
    ];
    let point = starts(tail, &["から", "まで", "ごろ", "すぎ", "まえ", "いこう"]);
    let clock = match reading {
        // 代表は知事から: は is a particle unless a day comes before it.
        "はちじ" => {
            point && (before.is_empty() || follows(before, &["あした", "あす", "きょう", "ようび"]))
        }
        "くじ" => point,
        _ => {
            point
                || tail
                    .strip_prefix('に')
                    .is_some_and(|action| !starts(action, &object))
        }
    };
    clock.then_some(HomophoneHint {
        reading,
        surface,
        cost_delta: -2_600,
    })
}

/// Whether the text ends in an hour, so that にじゅっぷん after it is 二十分.
pub(in crate::conversion) fn ends_with_hour(before: &str) -> bool {
    HOURS.iter().any(|(reading, _)| before.ends_with(reading))
        || before
            .strip_suffix('じ')
            .is_some_and(|hour| hour.ends_with(is_digit))
}

/// 午後二時半 against 午後に自販, 八時半 against は + 事犯, and 深夜九時半 against 新薬.
fn hour_and_a_half(before: &str, rest: &str) -> Option<HomophoneHint> {
    let (reading, surface) = [
        ("にじはん", "二時半"),
        ("はちじはん", "八時半"),
        ("くじはん", "九時半"),
    ]
    .into_iter()
    .find(|(reading, _)| rest.starts_with(reading))?;
    let machine = starts(&rest[reading.len()..], &["き", "ばい"]);
    (ends_with_part_of_day(before) && !machine).then_some(HomophoneHint {
        reading,
        surface,
        cost_delta: -4_600,
    })
}

/// 午前, 午後 and the like: an hour follows them more often than anything else.
/// 事故による惨事 ends in the verb よる.
fn ends_with_part_of_day(before: &str) -> bool {
    follows(
        before,
        &[
            "ごぜん",
            "ごご",
            "あさ",
            "けさ",
            "よる",
            "ゆうがた",
            "しんや",
            "そうちょう",
        ],
    ) && !before.ends_with("による")
}

/// What follows 午後二時, and not 午後に時間, 午後に自習, 午後に辞任 or 午後に自販機.
fn after_a_time(tail: &str) -> bool {
    tail.is_empty()
        || (starts(
            tail,
            &[
                "に",
                "の",
                "を",
                "は",
                "が",
                "と",
                "で",
                "から",
                "まで",
                "ごろ",
                "すぎ",
                "まえ",
                "いこう",
                "しゅうごう",
                "かいし",
            ],
        ) && !starts(tail, &["にん", "はん", "はつ", "どう"]))
}

/// 間 after an amount, and not 患者, 完了 or 感覚.
const SPAN_TAILS: &[&str] = &["かんの", "かんで", "かんに", "かんだけ", "かんは", "かんも"];

/// A short length of time whose reading is also a splice or a rare word: に時間,
/// 胡粉, に秒, 重病. These tails say how long something takes. に cannot open a
/// sentence or follow は, が or を, so only there can it be the number.
fn short_duration(before: &str, rest: &str) -> Option<HomophoneHint> {
    let (reading, surface, discount) = [
        ("にじかん", "二時間", 2_600),
        ("ごふん", "五分", 2_600),
        ("さんぷん", "三分", 2_600),
        ("にびょう", "二秒", 2_600),
        ("さんびょう", "三秒", 2_600),
        ("ごびょう", "五秒", 2_600),
        ("じゅうびょう", "十秒", 3_200),
    ]
    .into_iter()
    .find(|(reading, ..)| rest.starts_with(reading))?;
    let tail = &rest[reading.len()..];
    let hours = reading == "にじかん";
    let duration = starts(
        tail,
        &[
            "かか",
            "いない",
            "いじょう",
            "まえ",
            "おき",
            "ほど",
            "くらい",
            "ぐらい",
            "かんかく",
            "まつ",
            "まっ",
            "まち",
            "ごと",
            "たっ",
            "たつ",
            "おくれ",
        ],
    ) || (!hours && (tail == "かん" || starts(tail, SPAN_TAILS)))
        || (tail.starts_with('で') && reading != "じゅうびょう")
        || (hours
            && starts(
                tail,
                &[
                    "の",
                    "ご",
                    "はん",
                    "べんきょう",
                    "れんしゅう",
                    "さぎょう",
                    "はし",
                    "ねむ",
                    "ねた",
                    "ねる",
                    "はたら",
                    "あるい",
                    "はなし",
                    "つづ",
                ],
            ));
    let number = match reading {
        // 母に ends in the noun はは, not in the particle.
        "にじかん" | "にびょう" => {
            before.is_empty()
                || (follows(before, &["は", "が", "を", "あと", "やく"])
                    && !before.ends_with("はは"))
        }
        // 二十秒 is one number.
        "じゅうびょう" => !before.ends_with('に'),
        _ => true,
    };
    (duration && number).then_some(HomophoneHint {
        reading,
        surface,
        cost_delta: -discount,
    })
}

/// 一月七日: after a month, なのか and いつか are days, unless the sentence goes on
/// as a question (七月なのかな, 七月なのかどうか). 七日ごろ needs no month.
fn day_after_month(before: &str, rest: &str) -> Option<HomophoneHint> {
    if !(before.is_empty() && rest.starts_with("なのかごろ")) {
        let month = before.strip_suffix("がつ")?;
        if month.is_empty() || follows(month, &["しょう", "なん"]) {
            return None;
        }
    }
    let (reading, surface, discount) = [("なのか", "7日", 1_000), ("いつか", "5日", 1_500)]
        .into_iter()
        .find(|(reading, ..)| rest.starts_with(reading))?;
    let tail = &rest[reading.len()..];
    let day = tail.is_empty()
        || starts(
            tail,
            &[
                "に",
                "の",
                "から",
                "まで",
                "は",
                "が",
                "を",
                "ご",
                "いこう",
                "いぜん",
                "いない",
                "いがい",
                "で",
                "と",
            ],
        );
    (day && !asks(tail)).then_some(HomophoneHint {
        reading,
        surface,
        cost_delta: -discount,
    })
}

/// 三時間間隔, 10分間隔: a measured amount before かんかく is a distance. Without
/// a number 時間感覚 stays, and に or く may end the word before (彼に時間感覚).
fn after_measure(before: &str) -> bool {
    const UNITS: [&str; 11] = [
        "じかん",
        "ふん",
        "ぷん",
        "びょう",
        "しゅうかん",
        "かげつ",
        "めーとる",
        "せんち",
        "みり",
        "きろ",
        "ぎょう",
    ];
    UNITS
        .into_iter()
        .filter_map(|unit| before.strip_suffix(unit))
        .any(|number| {
            number.ends_with(is_digit)
                || matches!(number, "に" | "く")
                || follows(number, &["はに", "がに", "をに"])
                || follows(
                    number,
                    &[
                        "いち",
                        "いっ",
                        "さん",
                        "よん",
                        "よ",
                        "ご",
                        "ろく",
                        "ろっ",
                        "なな",
                        "しち",
                        "はち",
                        "はっ",
                        "じゅう",
                        "じゅうに",
                        "じゅうく",
                        "じゅっ",
                        "じっ",
                        "すう",
                    ],
                )
        })
}

/// 五時以降, not 移行. 第三次移行 counts stages, and 漢字移行 has no number.
fn after_hour(before: &str) -> bool {
    before.strip_suffix('じ').is_some_and(|hour| {
        hour.ends_with(is_digit)
            || [
                "いち",
                "に",
                "さん",
                "よ",
                "ご",
                "ろく",
                "しち",
                "はち",
                "く",
                "じゅう",
            ]
            .into_iter()
            .filter_map(|digit| hour.strip_suffix(digit))
            .any(|head| {
                head.is_empty() || follows(head, &["じゅう", "は"]) || ends_with_part_of_day(head)
            })
    })
}

/// 七月なのかを確認する: the clause before the particle is a question.
fn asks(tail: &str) -> bool {
    tail.strip_prefix(['を', 'で', 'は', 'が', 'と'])
        .is_some_and(|verb| {
            starts(
                verb,
                &[
                    "かくにん",
                    "しら",
                    "しり",
                    "しる",
                    "きい",
                    "きき",
                    "きく",
                    "きかれ",
                    "おしえ",
                    "はんだん",
                    "きめ",
                    "かんが",
                    "おも",
                    "わか",
                    "ふめい",
                    "みてい",
                    "まよ",
                    "もめ",
                    "いけん",
                    "とわ",
                    "ぎもん",
                    "きにな",
                    "はっきり",
                    "あいまい",
                    "たずね",
                ],
            )
        })
}

// 質 is good, high, kept or asked for. 室 alone is a room (室を借りる).
fn quality_context(tail: &str) -> bool {
    if starts(tail, &["よりりょう", "とりょう", "もりょうも"]) {
        return true;
    }
    tail.strip_prefix(['を', 'が', 'の', 'は', 'も'])
        .is_some_and(|predicate| {
            starts(
                predicate,
                &[
                    "あげ",
                    "あが",
                    "たか",
                    "ひく",
                    "さげ",
                    "さが",
                    "おと",
                    "おち",
                    "たも",
                    "いい",
                    "いじ",
                    "よい",
                    "よく",
                    "よか",
                    "わる",
                    "こうじょう",
                    "かいぜん",
                    "ていか",
                    "ひょうか",
                    "ほしょう",
                    "じゅうし",
                    "もとめ",
                    "とう",
                    "とわ",
                    "ちが",
                    "ことな",
                    "もんだい",
                ],
            )
        })
}

// 服が着れない is a common colloquial form, so the subject may be something worn.
fn after_garment(before: &str) -> bool {
    follows(
        before,
        &[
            "ふくが",
            "ずぼんが",
            "しゃつが",
            "すーつが",
            "こーとが",
            "どれすが",
            "すかーとが",
            "せーたーが",
            "わんぴーすが",
            "きものが",
            "ゆかたが",
            "みずぎが",
        ],
    )
}

/// 公正な評価: only an adjectival noun takes な before a noun, so 構成 and 対象
/// cannot stand there. なの, なので, なら and など follow any noun.
fn adjectival_noun(rest: &str) -> Option<HomophoneHint> {
    [
        ("こうせい", "公正", 700),
        ("たいしょう", "対称", 2_100),
        ("かだい", "過大", 1_500),
    ]
    .into_iter()
    .find(|(reading, ..)| {
        rest.strip_prefix(reading)
            .and_then(|tail| tail.strip_prefix('な'))
            .is_some_and(|noun| {
                // 構成なし ends there or takes a particle; 公正な審査 goes on.
                let none = noun.strip_prefix('し').is_some_and(|after| {
                    after.is_empty()
                        || starts(after, &["の", "で", "に", "と", "だ", "は", "が", "も"])
                });
                !noun.is_empty()
                    && !none
                    && !starts(noun, &["の", "ん", "ら", "ど", "く", "い", "かっ", "り"])
            })
    })
    .map(|(reading, surface, discount)| HomophoneHint {
        reading,
        surface,
        cost_delta: -discount,
    })
}

// 期限が切れています. The path 着 + れ, a colloquial potential of 着る, is
// otherwise cheaper than the verb. きれい is another word.
fn expiry(tail: &str) -> bool {
    starts(tail, &["て", "た", "る", "な", "ま", "そう", "ず", "ば"])
}

/// A suffix priced for its place after a noun must not open a phrase. 側 is
/// がわ there (会社側), so かわ means a river or a skin wherever it stands.
fn stray_suffix(before: &str, rest: &str) -> Option<HomophoneHint> {
    let (reading, surface) = if starts(
        rest,
        &[
            "かわを",
            "かわが",
            "かわに",
            "かわで",
            "かわの",
            "かわは",
            "かわも",
        ],
    ) {
        ("かわ", "側")
    } else if before.is_empty() && rest.strip_prefix("そう").is_some_and(demonstrative_context) {
        ("そう", "層")
    } else {
        return None;
    };
    Some(HomophoneHint {
        reading,
        surface,
        cost_delta: 1_300,
    })
}

// そうに違いない opens a sentence with a demonstrative, never with a layer.
fn demonstrative_context(tail: &str) -> bool {
    starts(
        tail,
        &[
            "にちがい",
            "にきまって",
            "としか",
            "とはいえ",
            "とはおも",
            "とはかぎ",
            "とはしら",
            "ともいえ",
            "ともかぎ",
            "はいって",
            "はいえ",
            "はおも",
            "はなら",
            "はさせ",
            "もいって",
            "もいえ",
        ],
    )
}

// The payment is evidence for acceptance of goods, unless the preceding
// noun identifies a training session. Never reprice bare けんしゅう.
fn acceptance_context(before: &str, tail: &str) -> bool {
    follows(
        before,
        &[
            "のうひんの",
            "のうひんぶつの",
            "せいかぶつの",
            "しょうひんの",
        ],
    ) || (before.is_empty()
        && tail.strip_prefix("ごに").is_some_and(|action| {
            starts(
                action,
                &["しはら", "だいきんを", "せいきゅうしょを", "そうきん"],
            )
        }))
}

// 五件以上が発生 counts; システムに異常が発生 reports a fault. A quantity
// ends in its unit, so a particle or nothing before the word means a fault.
fn fault_context(before: &str, event: &str) -> bool {
    (before.is_empty() || follows(before, &["に", "で", "の", "が", "は", "も", "を"]))
        && starts(
            event,
            &[
                "をけんち",
                "のけんち",
                "がはっせい",
                "のはっせい",
                "がみつか",
                "をみつけ",
                "がおき",
                "をつうち",
                "のげんいん",
            ],
        )
}

fn proofreading_context(before: &str, tail: &str) -> bool {
    // 文章を校正 is the editing sense in context pair p046. A following
    // noun (文章を構成する要素) can instead describe the parts of a text.
    let predicate = matches!(
        tail,
        "" | "する" | "します" | "した" | "しました" | "してください"
    );
    if before.ends_with("げんこうの") {
        tail.starts_with("をいらい")
    } else if let Some(lead) = before.strip_suffix("ぶんしょうを") {
        (predicate
            && (lead.is_empty()
                || follows(
                    lead,
                    &[
                        "この",
                        "その",
                        "いんさつまえに",
                        "こうかいまえに",
                        "ごじをなおすために",
                    ],
                )))
            || starts(tail, &["してだつじ", "してごじ", "してまちがい"])
    } else {
        predicate && follows(before, &["げらを", "げんこうを", "こうせいずりを"])
    }
}

// The suffix りょう is a separate edge in 利用 + 料/量. A change to
// usage alone says nothing about whether it is measured or billed.
fn fee_context(before: &str, tail: &str) -> bool {
    follows(before, &["げつがくのりよう", "ねんがくのりよう"])
        || starts(
            tail,
            &[
                "をしはら",
                "をせいきゅう",
                "がねあげ",
                "がねさげ",
                "をはらう",
            ],
        )
        || tail.strip_prefix("が").is_some_and(|amount| {
            let unit = amount.trim_start_matches(is_digit);
            unit.len() < amount.len() && unit.starts_with("えん")
        })
}

fn is_digit(ch: char) -> bool {
    ch.is_ascii_digit() || ('０'..='９').contains(&ch)
}

fn reunion_context(before: &str, tail: &str) -> bool {
    if starts(tail, &["でだきあ", "をよろこび", "をよろこん"])
        || follows(before, &["どうそうかいでの", "そつぎょういらいの"])
    {
        return true;
    }
    // An elapsed time by itself also fits a service or event restarting.
    let companion = before
        .strip_suffix("ねんぶりの")
        .map(|prefix| prefix.trim_end_matches(is_digit))
        .unwrap_or(before);
    follows(
        companion,
        &[
            "おんしとの",
            "きゅうゆうとの",
            "ともだちとの",
            "かぞくとの",
            "ゆうじんとの",
        ],
    )
}

fn date_context(after: &str) -> bool {
    // A destination followed by a movement verb identifies the day. A
    // bare はいった alone cannot distinguish は + 行った from 入った.
    let visit = after.strip_prefix("は").unwrap_or(after);
    if starts(visit, &["あいにいっ", "むかえにいっ", "くるといっ"])
        || [
            "えき",
            "みせ",
            "がっこう",
            "かいしゃ",
            "きょうしつ",
            "へや",
            "としょかん",
            "やくそくのばしょ",
        ]
        .iter()
        .any(|place| {
            visit
                .strip_prefix(place)
                .is_some_and(|action| starts(action, &["にいっ", "へいっ", "にはいっ"]))
        })
    {
        return true;
    }
    // A time expression can straddle two edges (昨日の + 夜に地震が).
    // A topic particle alone is ambiguous: 機能は有効, 昨日は寒かった.
    if let Some(time) = after.strip_prefix("の") {
        return starts(
            time,
            &[
                "あさに",
                "ひるに",
                "よるに",
                "ゆうがたに",
                "ごごに",
                "ごぜんに",
            ],
        );
    }
    let Some(body) = after.strip_prefix("は") else {
        return false;
    };
    starts(
        body,
        &[
            "ありがとう",
            "どうもありがとう",
            "おせわ",
            "おつかれ",
            "しつれい",
            "ごさんか",
            "おじかん",
            "あめが",
            "よくねむ",
        ],
    ) || starts(
        body.strip_prefix("とても")
            .or_else(|| body.strip_prefix("ほんとうに"))
            .unwrap_or(body),
        &["たのしかっ", "さむかっ", "あつかっ", "いそがしかっ"],
    )
}

fn after_repair(before: &str) -> bool {
    follows(before, &["さいきどうしたら", "ふぐあいが", "えらーが"])
        || ["をかえたら", "をもどしたら", "をこうかんしたら"]
            .iter()
            .any(|action| {
                before.strip_suffix(action).is_some_and(|noun| {
                    follows(
                        noun,
                        &["せってい", "けーぶる", "でんち", "ぶひん", "はいせん"],
                    )
                })
            })
}

// A count separates the example from its verb, so a contiguous
// 例を挙げる dictionary entry cannot cover it.
fn after_example_count(before: &str) -> bool {
    let counted = before.strip_suffix("ほど").unwrap_or(before);
    ["ひとつ", "ふたつ", "みっつ", "よっつ", "いつつ", "いくつか"]
        .iter()
        .any(|count| {
            counted.strip_suffix(count).is_some_and(|object| {
                follows(object, &["れいを", "りゆうを", "こうほを"])
                    && !object.ends_with("おれいを")
            })
        })
}

fn after_opening(before: &str) -> bool {
    let before = before
        .strip_suffix("まだ")
        .or_else(|| before.strip_suffix("すこし"))
        .unwrap_or(before);
    follows(
        before,
        &["どあが", "まどが", "ひきだしが", "ふたが", "げんかんが"],
    ) || ["のに", "はずなのに"].iter().any(|link| {
        before
            .strip_suffix(link)
            .is_some_and(|action| follows(action, &["かぎをかけた", "しめた", "とじた"]))
    })
}

#[cfg(test)]
mod tests {
    use super::HomophoneHint;

    #[test]
    fn the_nearest_context_must_support_the_word() {
        for (left, right) in [
            ("くすりをかえたら", "なおった"),
            ("かれにあいに", "いって"),
            ("びょういんに", "なんどもいって"),
            ("しりょうのきょかを", "もらってかえる"),
            ("どあのまえのせきが", "あいてる"),
            ("ひくいが", "しんこくする"),
            ("この", "きのうはとてもさむかった"),
            ("", "きのうのせってい"),
            ("", "きのうはかいしゃでつかう"),
            ("", "きのうはいったのにいなかった"),
            ("", "きのうはえきにある"),
            ("", "いっかいだけ"),
            ("", "いっかいりばーとれいく"),
            ("", "1かいりばーとする"),
            ("たんとうのいろに", "かわります"),
            ("かばんに", "つきます"),
            ("ねだんをみっつほど", "あげる"),
            ("おれいをひとつ", "あげる"),
        ] {
            assert!(HomophoneHint::at(left, right).is_none(), "{left} + {right}");
        }
    }

    #[test]
    fn ambiguous_readings_require_evidence_for_the_intended_sense() {
        for (before, rest) in [
            ("しゃいん", "けんしゅうごにしはらう"),
            ("", "けんしゅうごにじゅこうりょうをはらう"),
            ("ぶんしょうを", "こうせいするぶひん"),
            ("きしょうてんけつでぶんしょうを", "こうせいする"),
            ("3つめの", "かどまつ"),
            ("10ねんぶりの", "さいかい"),
            ("ろせんの10ねんぶりの", "さいかい"),
            ("しゅっぱつじこくが", "はやい"),
            ("さきに", "いっちゃだめだよ"),
            ("", "かえるところをみられた"),
            ("じこくをばあいによっては", "やめる"),
            ("さーびすのりよう", "りょうがかわった"),
            ("さーびすのりよう", "りょうが100ぎが"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn a_clock_hour_needs_a_word_that_follows_a_point_in_time() {
        for (reading, tail, word) in [
            ("ごじ", "からかいぎ", "五時"),
            ("さんじ", "までに", "三時"),
            ("にじ", "すぎ", "二時"),
            ("くじ", "いこう", "九時"),
            ("じゅうじ", "にしゅうごう", "十時"),
        ] {
            let hint = HomophoneHint::at("", &format!("{reading}{tail}")).unwrap();
            assert_eq!(hint.adjust(reading, word, 5_000), 2_400, "{reading}{tail}");
        }
        for rest in [
            "ごじ",
            "ごじをなおす",
            "ごじにきづく",
            "くじにあたる",
            "にじにかかる",
            "さんじにそなえる",
            "にじのいろ",
        ] {
            assert!(HomophoneHint::at("", rest).is_none(), "{rest}");
        }
    }

    #[test]
    fn an_hour_follows_a_part_of_the_day() {
        for (before, rest, reading, word) in [
            ("ごぜん", "にじ", "にじ", "二時"),
            ("かいぎはごご", "にじはん", "にじはん", "二時半"),
            ("ごご", "はちじにあう", "はちじ", "八時"),
            ("ごご", "ろくじの", "ろくじ", "六時"),
            ("よる", "じゅうじごろ", "じゅうじ", "十時"),
            ("あさ", "ごじ", "ごじ", "五時"),
            ("かいぎは", "はちじさんじゅっぷん", "はちじ", "八時"),
            ("", "にじにじゅうごふん", "にじ", "二時"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert_eq!(hint.adjust(reading, word, 5_000), 400, "{before} + {rest}");
        }
        for rest in ["よるじゅうじ", "よる10じ", "よるじゅういちじに"] {
            let hint = HomophoneHint::at("", rest).unwrap();
            assert!(hint.adjust("よる", "夜", 5_000) < 5_000, "{rest}");
        }
        for (before, rest) in [("", "はちじから"), ("あした", "はちじまで")] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert_eq!(hint.adjust("はちじ", "八時", 5_000), 2_400, "{before}");
        }
        for (before, rest) in [
            ("ごご", "にじかんがある"),
            ("ごご", "にじしゅうする"),
            ("ごご", "にじにんした"),
            ("ごご", "にじぶんで"),
            ("ごご", "にじしんがあった"),
            ("ごご", "にじはんきで"),
            ("じこによる", "さんじ"),
            ("じこに", "よるさんじ"),
            ("", "よるにじかんがある"),
            ("そら", "にじがでた"),
            ("だいひょう", "はちじから"),
            ("ろ", "くじから"),
            ("ろ", "くじじゅっぷん"),
            ("じゅう", "いちじじゅっぷん"),
            ("", "にじじゅうぶん"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn after_an_hour_iko_is_a_point_in_time() {
        for before in [
            "ごじ",
            "19じ",
            "ごごろくじ",
            "あさにじ",
            "じゅうにじ",
            "かいぎははちじ",
        ] {
            let hint = HomophoneHint::at(before, "いこうに").unwrap();
            assert_eq!(hint.adjust("いこう", "以降", 5_000), 3_000, "{before}");
        }
        for (before, rest) in [
            ("かんじ", "いこう"),
            ("だいさんじ", "いこう"),
            ("ごじ", "いこうさぎょう"),
            ("くらうど", "いこう"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn a_short_length_of_time_needs_a_tail_that_measures_it() {
        for (rest, reading, word) in [
            ("にじかんべんきょうした", "にじかん", "二時間"),
            ("にじかんまった", "にじかん", "二時間"),
            ("ごふんかんかく", "ごふん", "五分"),
            ("にびょうで", "にびょう", "二秒"),
            ("じゅうびょうまつ", "じゅうびょう", "十秒"),
            ("ごびょうかん", "ごびょう", "五秒"),
        ] {
            let hint = HomophoneHint::at("", rest).unwrap();
            assert!(hint.adjust(reading, word, 5_000) < 5_000, "{rest}");
        }
        for (before, rest) in [
            ("", "じゅうびょうで"),
            ("", "じゅうびょうの"),
            ("", "ごびょう"),
            ("すぐ", "にびょうで"),
            ("", "ごふんかんじゃ"),
            ("に", "じゅうびょういない"),
            ("かれ", "にじかんかかる"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
        let hint = HomophoneHint::at("さんじゅっぷん", "まつ").unwrap();
        assert!(hint.adjust("まつ", "待つ", 5_000) < 5_000);
        assert!(HomophoneHint::at("ねん", "まつ").is_none());
        let hint = HomophoneHint::at("さんびょう", "かんで").unwrap();
        assert!(hint.adjust("かん", "間", 5_000) < 5_000);
        assert!(HomophoneHint::at("さんびょう", "かんじゃ").is_none());
    }

    #[test]
    fn a_fault_needs_a_particle_or_nothing_before_it() {
        for before in ["", "しすてむに", "さーばーの"] {
            let hint = HomophoneHint::at(before, "いじょうがはっせい").unwrap();
            assert!(hint.adjust("いじょう", "異常", 5_000) < 5_000);
        }
        for (before, rest) in [
            ("100けん", "いじょうがはっせい"),
            ("さんにん", "いじょうをみつけ"),
            ("", "いじょうです"),
            ("", "いじょうのとおり"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn an_adjectival_noun_leads_only_before_a_noun() {
        for (rest, reading, word, other) in [
            ("こうせいなひょうか", "こうせい", "公正", "構成"),
            ("こうせいなしんさ", "こうせい", "公正", "構成"),
            ("たいしょうなかたち", "たいしょう", "対称", "対象"),
            ("かだいなきたい", "かだい", "過大", "課題"),
        ] {
            let hint = HomophoneHint::at("", rest).unwrap();
            assert!(hint.adjust(reading, word, 5_000) < 5_000, "{rest}");
            assert_eq!(hint.adjust(reading, other, 5_000), 5_000, "{rest}");
        }
        for rest in [
            "こうせい",
            "こうせいな",
            "こうせいなので",
            "たいしょうなら",
            "たいしょうなんです",
            "かだいなし",
            "こうせいなしで",
            "かだいなど",
            "かだいなかった",
        ] {
            assert!(HomophoneHint::at("", rest).is_none(), "{rest}");
        }
    }

    #[test]
    fn an_expiry_raises_the_stem_of_wearing() {
        for rest in ["きれています", "きれた", "きれそう", "きれない"] {
            let hint = HomophoneHint::at("きげんが", rest).unwrap();
            assert_eq!(hint.adjust("き", "着", 15), 1_915, "{rest}");
            // 切れ keeps its price, so 糸が切れる still beats 意図.
            assert_eq!(hint.adjust("きれ", "切れ", 5_000), 5_000, "{rest}");
        }
        for (before, rest) in [
            ("はなが", "きれいです"),
            ("ふくを", "きれた"),
            ("このふくが", "きれない"),
            ("", "きれた"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn a_suffix_does_not_open_a_phrase() {
        for (before, rest, reading, suffix, word) in [
            ("", "かわをわたる", "かわ", "側", "川"),
            ("きのう", "かわであそぶ", "かわ", "側", "川"),
            ("", "そうにちがいない", "そう", "層", "そう"),
            ("", "そうはいえない", "そう", "層", "そう"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert_eq!(hint.adjust(reading, suffix, 2_000), 3_300, "{rest}");
            assert_eq!(hint.adjust(reading, word, 2_000), 2_000, "{rest}");
        }
        for (before, rest) in [
            // 層 is a thing here, or follows the noun it belongs to.
            ("", "そうにわける"),
            ("", "そうをかさねる"),
            ("ひんこん", "そうにちがいない"),
            // Words that only begin with the same kana.
            ("", "かわいい"),
            ("", "かわせ"),
        ] {
            assert!(
                HomophoneHint::at(before, rest).is_none(),
                "{before} + {rest}"
            );
        }
    }

    #[test]
    fn two_hours_need_a_duration_and_no_particle() {
        for (before, rest) in [
            ("", "にじかんで"),
            ("", "にじかんかかる"),
            ("かいぎは", "にじかんの"),
            ("あと", "にじかんいない"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert!(
                hint.adjust("にじかん", "二時間", 5_000) < 5_000,
                "{before}{rest}"
            );
        }
        for (before, rest) in [
            ("かれ", "にじかんの"),
            ("はは", "にじかんの"),
            ("", "にじかんが"),
            ("", "にじかんを"),
        ] {
            assert!(HomophoneHint::at(before, rest).is_none(), "{before}{rest}");
        }
    }

    #[test]
    fn a_month_is_followed_by_its_day() {
        for (before, rest, reading, day) in [
            ("しちがつ", "なのか", "なのか", "7日"),
            ("7がつ", "なのかに", "なのか", "7日"),
            ("らいねんのごがつ", "いつかまで", "いつか", "5日"),
            ("", "なのかごろに", "なのか", "7日"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert!(hint.adjust(reading, day, 5_000) < 5_000, "{before}{rest}");
        }
        for (before, rest) in [
            ("しちがつ", "なのかな"),
            ("しちがつ", "なのかどうか"),
            ("しちがつ", "なのかをかくにんする"),
            ("しちがつ", "なのかがわからない"),
            ("なんがつ", "なのか"),
            ("しょうがつ", "いつか"),
            ("", "いつかいく"),
            ("げんいんはこれ", "なのか"),
        ] {
            assert!(HomophoneHint::at(before, rest).is_none(), "{before}{rest}");
        }
    }

    #[test]
    fn an_interval_follows_a_measured_amount() {
        for before in [
            "さんじかん",
            "にじかん",
            "10ふん",
            "じゅっぷん",
            "いっしゅうかん",
            "5めーとる",
        ] {
            let hint = HomophoneHint::at(before, "かんかくで").unwrap();
            assert!(hint.adjust("かんかく", "間隔", 5_000) < 5_000, "{before}");
        }
        for before in ["", "じかん", "かれにじかん", "はやくじかん", "きんせん"]
        {
            assert!(
                HomophoneHint::at(before, "かんかくが").is_none(),
                "{before}"
            );
        }
    }

    #[test]
    fn an_election_counts_ballots() {
        for (before, rest) in [
            ("せんきょの", "ひょう"),
            ("とうひょうの", "ひょうをかぞえる"),
            ("こんかいのこうほしゃの", "ひょうが"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert!(hint.adjust("ひょう", "票", 5_000) < 5_000, "{before}{rest}");
        }
        for (before, rest) in [
            ("でーたの", "ひょう"),
            ("せんきょの", "ひょうじ"),
            ("せんきょの", "ひょうほん"),
            ("", "ひょう"),
        ] {
            assert!(HomophoneHint::at(before, rest).is_none(), "{before}{rest}");
        }
    }

    #[test]
    fn everyday_nouns_lead_their_suffix_at_the_start() {
        for (rest, reading, word) in [
            ("しつをあげる", "しつ", "質"),
            ("しつのたかいさーびす", "しつ", "質"),
            ("しつよりりょう", "しつ", "質"),
            ("うまれはきたです", "うまれ", "生まれ"),
            ("はがいたい", "は", "歯"),
            ("はがいたくて", "は", "歯"),
        ] {
            let hint = HomophoneHint::at("", rest).unwrap();
            assert!(hint.adjust(reading, word, 5_000) < 5_000, "{rest}");
        }
        for rest in [
            "しつがいき",
            "しつない",
            "しつをかりる",
            "しつをそうじする",
            "しつのまどをあける",
            "しつがひろい",
            "うまれる",
            "はがいたにかく",
            "はがき",
        ] {
            assert!(HomophoneHint::at("", rest).is_none(), "{rest}");
        }
        assert!(HomophoneHint::at("きょう", "しつをあける").is_none());
    }

    #[test]
    fn only_the_conflicting_zero_cost_stem_gets_a_penalty() {
        let movement = HomophoneHint::at("ひとりでさきに", "いっちゃう").unwrap();
        assert!(movement.adjust("いっ", "言っ", 0) > 0);
        assert_eq!(movement.adjust("いっ", "行っ", 50), 50);
        assert_eq!(movement.adjust("いっちゃ", "言っ茶", 0), 0);
        let speech = HomophoneHint::at("けつまつをさきに", "いっちゃった").unwrap();
        assert!(speech.adjust("いっちゃ", "行っちゃ", 50) > 50);
        assert_eq!(speech.adjust("いっ", "言っ", 0), 0);
    }

    #[test]
    fn spoken_actions_keep_their_own_edges() {
        for (before, rest, span, word) in [
            ("もう", "いっかいりせっとする", "いっかい", "一回"),
            ("たんとうのものに", "かわります", "かわり", "代わり"),
            ("ごじごろに", "つきます", "つき", "着き"),
            ("れいをみっつほど", "あげる", "あげる", "挙げる"),
            ("りゆうをふたつ", "あげた", "あげた", "挙げた"),
        ] {
            let hint = HomophoneHint::at(before, rest).unwrap();
            assert!(hint.adjust(span, word, 2000) < 2000);
        }
    }

    #[test]
    fn only_a_matching_stem_and_kana_tail_receive_a_bounded_discount() {
        let hint = HomophoneHint::at("さいきどうしたら", "なおりました").unwrap();
        assert!(!hint.covers("な".len()));
        assert_eq!(hint.adjust("なおりました", "直りました", 1000), 360);
        assert_eq!(hint.adjust("なおり", "直り", 10), 0);
        assert_eq!(hint.adjust("なおり", "治り", 1000), 1000);
        assert_eq!(hint.adjust("なおり", "直リ", 1000), 1000);
    }
}
