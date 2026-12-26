//! Local evidence for homophones whose preferred dictionary entry depends
//! on a neighbouring phrase (#537). Keep the cue outside the priced word:
//! merging a verb, its arguments and a conditional into one dictionary
//! entry would lose the boundaries used to edit the conversion.

#[derive(Clone, Copy)]
pub(in crate::conversion) struct HomophoneHint {
    reading: &'static str,
    surface: &'static str,
    discount: i64,
}

fn follows(before: &str, cues: &[&str]) -> bool {
    cues.iter().any(|cue| before.ends_with(cue))
}

fn starts(text: &str, cues: &[&str]) -> bool {
    cues.iter().any(|cue| text.starts_with(cue))
}

impl HomophoneHint {
    /// Check once per reading position, before enumerating the words there.
    /// The discounts cover the observed split-path differences. They do
    /// not add an entry or remove an alternative.
    pub(in crate::conversion) fn at(before: &str, rest: &str) -> Option<Self> {
        let (reading, surface, discount) = match rest.chars().next()? {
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
            discount,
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
            return (cost - self.discount).max(0);
        }
        cost
    }
}

fn date_context(after: &str) -> bool {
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
