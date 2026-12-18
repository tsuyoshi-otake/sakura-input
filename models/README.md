# Release model artifacts

`sakura-rerank-tiny-v1/` contains the self-authored Sakura reranker artifact
that is packaged by the normal installer. The ONNX file is committed so a
tagged Sakura Input checkout can reproduce its installer without relying on an
unversioned sibling checkout or mutable network model download.

The source research manifest remains byte-identical evidence of the training
run. Since Issue #440 it is the sakura-rerank Issue #29 report
(`reports/issue-29-distill-gate.json` at release `v0.1.0-research.3`), which
pins the student checkpoint, both ONNX exports, the gate (score L, tau 1.7),
and the research-time decision. It records the quality-gate state at training
time. Product distribution
authorization and the MIT license are expressed separately in the generated
runtime manifest; the build must not rewrite the measured Gate A result.

The second model, `sakura-continuation-research.5/` (#521), uses seed
`20260814` from the 100M-character experiment. Its research manifest is the
unchanged [Issue #33 report](https://github.com/tsuyoshi-otake/sakura-rerank/blob/v0.1.0-research.5/reports/issue-33-expanded-protection-v1.json).
The owner separately authorized MIT redistribution of this ONNX export in
Sakura Input on 2026-12-18. This does not authorize other weights or corpora.
See [training sources](../THIRD_PARTY_NOTICES.md#sakura-reranker-model-training-data).

Import only through `scripts/import-sakura-rerank-release-model.ps1` with
`-SourceModel` and `-SourceResearchManifest`. Add `-Continuation` for the
research.5 pair. The importer checks exact lengths and SHA-256 before
copying and refuses to overwrite either destination. Normal builds use
these tracked pairs. The release worker checks the combined manifest and
both models before accepting requests.
