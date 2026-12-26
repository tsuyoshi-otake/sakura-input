//! Local evidence for homophones whose preferred dictionary entry depends
//! on a neighbouring phrase (#537). Keep the cue outside the priced word:
//! merging a verb, its arguments and a conditional into one dictionary
//! entry would lose the boundaries used to edit the conversion.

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
        let (reading, surface, discount) = match rest.chars().next()? {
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
