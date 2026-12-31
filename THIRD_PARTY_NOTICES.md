# Third-party notices

## Mitsume v1 nano

The installer includes [Mitsume v1 nano](https://huggingface.co/sizumita/mitsume-v1-nano/tree/439969321d08f1a198bb0ce77cb933d98b35bd3f)
and a CPU worker built from [mitsume-engine](https://github.com/sizumita/mitsume-engine/tree/2eb502377e1b4fcb04fdd3fa20f801dca2b86772)
under Apache-2.0. The adapter is Sakura code. See `mitsume/NOTICES.txt` in the
installed version or [the bundled notices](models/mitsume/NOTICES.txt) for
the licenses, including ggml, the embedded Mozc and Unicode data and Rust dependencies.

## Dictionary sources

Sakura Input bundles derived dictionary data from the following pinned
sources. `data/SOURCES.lock` is the machine-readable source of truth for the
repository URLs, revisions, source paths, and transformation policy.

| Component | Use | License notice |
|---|---|---|
| Google Mozc OSS dictionary | Base Japanese lexicon and connection costs | `THIRD_PARTY_LICENSES/mozc-dictionary.txt` |
| smile-chat public Japanese glossary | IT-domain surface, reading, alias, domain, and description overlay | `THIRD_PARTY_LICENSES/smile-chat-public-MIT.txt` |
| Japanese WordNet 1.1 (NICT / Francis Bond and contributors) | Optional Japanese definitions and explicit WordNet relations in the generated dictionary detail table | `THIRD_PARTY_LICENSES/japanese-wordnet-1.1-NICT.txt` |
| Microsoft ONNX Runtime 1.28.0 | Out-of-process execution of the bundled Sakura reranker | Installed as `licenses/onnxruntime-MIT.txt` and `licenses/onnxruntime-ThirdPartyNotices.txt` |
| Japanese Wikipedia text (Wikipedia contributors) | Training text for the bundled Sakura reranker model; no Wikipedia text is shipped | CC BY-SA 4.0, see the attribution below |
| Tohoku University NLP Group, [Japanese BERT v3](https://huggingface.co/tohoku-nlp/bert-base-japanese-v3) | Modified for first-Space ranking by quantizing whole-token vocabulary positions for matching dictionary nouns. No BERT inference or model weights are bundled. | Apache License 2.0, full text in the installed `mitsume/NOTICES.txt` |
| Google and the [UD Japanese-GSD contributors](https://github.com/UniversalDependencies/UD_Japanese-GSD/tree/r2.16), release 2.16 | Training partition used to fit six numerical coefficients for comparing nouns. No sentences or per-word training counts are included. | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/) |

The Mozc dictionary is a mixed-license data set rather than a BSD-only work.
The bundled notice preserves Google BSD-3-Clause terms, the IPAdic/ICOT
conditions, and the Okinawa dictionary Public Domain notice. The smile-chat
files used here are below the repository's `frontend/public/LICENSE` boundary
and are MIT licensed.

The smile-chat Japanese glossary was written by the owner of this repository,
tsuyoshi-otake, while smile-chat was distributed under the MIT License, and is
used here under that license. The copyright line in
`THIRD_PARTY_LICENSES/smile-chat-public-MIT.txt` is the one in smile-chat's
`frontend/public/LICENSE` file and names the author of that file, not the
author of the glossary.

Japanese WordNet data is separate third-party dictionary data, not Sakura's
MIT-licensed program code. Its NICT license permits use, modification, and
distribution provided that its copyright, disclaimer, and license statements
are preserved; it does not grant endorsement or publicity use of NICT's name.

The normal installer also bundles Microsoft ONNX Runtime 1.28.0 beside the
out-of-process neural worker. The release staging process copies the exact MIT
license and third-party notices from the pinned official ONNX Runtime archive
into the installed `licenses` directory.

## Sakura reranker model training data

The bundled Sakura reranker model (`neural/sakura-rerank-tiny-v1/model.onnx`)
is the repository's own model and is distributed under the MIT License. The
repository owner approved MIT distribution of the first bundled model on
2026-08-14 and of the current distilled model (Issue #440) on
2026-11-07. It was trained in the
separate `sakura-rerank` research repository on text spans selected from the
Japanese Wikipedia database dump of 2026-08-01
(`jawiki-20260801-pages-articles-multistream`,
https://dumps.wikimedia.org/jawiki/20260801/). Candidate training rows were
screened by an OpenAI GPT model acting as an automated reviewer. The current
model was distilled from an ensemble of three models trained on the same rows
(sakura-rerank Issue #29); no other training text was added. The model
contains learned weights only; no Wikipedia text is included in this
repository or in the installer.

The separately trained continuation model
(`neural/sakura-rerank-tiny-v1/continuation.onnx`, research.5, seed 20260814)
is distributed under the MIT License with the repository owner's approval
on 2026-12-18 (#521). Its [training source report](https://github.com/tsuyoshi-otake/sakura-rerank/blob/v0.1.0-research.5/reports/issue-33-expanded-source-v1.json)
records 89,371,414 characters from the same Japanese Wikipedia dump and
10,628,674 characters from 546 works made available by
[Aozora Bunko](https://www.aozora.gr.jp/) and its contributors.
The installer contains the learned weights and no source texts.

Attribution: the Wikipedia training text is from Japanese Wikipedia, written by
Wikipedia contributors (https://ja.wikipedia.org/), and is available under the
Creative Commons Attribution-ShareAlike 4.0 International License
(https://creativecommons.org/licenses/by-sa/4.0/) and the GNU Free
Documentation License. Whether these terms apply to a model trained on the
text is not settled; this attribution is given so the training source is
known.

## Application icon

The icon files in `assets/sakura-input-icon/` are colour-shifted versions of
the Sakura Editor NEXT application icon (`sakura_editor_next.png`). The
repository owner, tsuyoshi-otake, holds the copyright in Sakura Editor NEXT and
its icon, and the derived icon is distributed here under this repository's MIT
License.
