[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceModel,
    [Parameter(Mandatory)][string]$SourceResearchManifest,
    [Parameter(Mandatory)][string]$WorkerExe,
    [Parameter(Mandatory)][string]$RuntimeDll,
    [Parameter(Mandatory)][string]$RuntimeLicense,
    [Parameter(Mandatory)][string]$RuntimeNotices,
    [Parameter(Mandatory)][string]$ModelLicense,
    [Parameter(Mandatory)][string]$OutputDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$expectedResearchManifestSha256 = '42fbc5af761194b01375dd71e6e34a71ea028a9d9f5337e4c861ee25cbaebed3'
$expectedModelSha256 = 'a58ebea1257cdc2507b02acb8b7e958181f05577fb629d7928eb1f02fe078686'
$expectedModelBytes = 7467219L
$continuationSha256 = 'c16f4305d7db7e059545c9972e891ba68e3e897da1169ec49445fc0a3cf9f62e'
$continuationBytes = 5449502L
$continuationReportSha256 = '33e8d190b1f82b15e2893bdbbe3154b7a3c6c03d2bd30bad97b7155598236da3'

function Resolve-RequiredFile {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Name)
    $resolved = [IO.Path]::GetFullPath($Path)
    if (-not [IO.File]::Exists($resolved)) {
        throw "$Name is missing: $resolved"
    }
    return $resolved
}

function Get-Sha256 {
    param([Parameter(Mandatory)][string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    try {
        $algorithm = [Security.Cryptography.SHA256]::Create()
        try {
            return ([BitConverter]::ToString($algorithm.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
        } finally {
            $algorithm.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

$model = Resolve-RequiredFile $SourceModel 'Sakura model'
$researchManifestPath = Resolve-RequiredFile $SourceResearchManifest 'Sakura research manifest'
$worker = Resolve-RequiredFile $WorkerExe 'Sakura neural worker'
$runtime = Resolve-RequiredFile $RuntimeDll 'ONNX Runtime DLL'
$runtimeLicense = Resolve-RequiredFile $RuntimeLicense 'ONNX Runtime license'
$runtimeNotices = Resolve-RequiredFile $RuntimeNotices 'ONNX Runtime third-party notices'
$modelLicense = Resolve-RequiredFile $ModelLicense 'Sakura model license'
$output = [IO.Path]::GetFullPath($OutputDirectory)

if ((Get-Sha256 $researchManifestPath) -ne $expectedResearchManifestSha256) {
    throw 'Sakura research manifest hash does not match the reviewed Issue #29 report'
}
# The research manifest is the byte-identical sakura-rerank Issue #29 report
# (reports/issue-29-distill-gate.json, release v0.1.0-research.3). It records
# the research-time state, which this script must not rewrite: Gate A failed,
# final holdout unused, distribution and production change not authorized
# there. Product distribution is authorized separately in the runtime manifest.
$research = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($researchManifestPath)) | ConvertFrom-Json
if ($research.schema_version -ne 1 -or
    $research.report_kind -ne 'sakura_rerank_issue29_distill_gate' -or
    $research.issue -ne 29 -or
    $research.status -ne 'research_only_gate_a_failed' -or
    $research.final_holdout_used -ne $false -or
    $research.artifact_distribution_authorized -ne $false -or
    $research.production_change_authorized -ne $false -or
    $research.raw_text_in_report -ne $false -or
    $research.raw_stable_ids_in_report -ne $false -or
    $research.decision.adopted -ne $true -or
    $research.export.criterion_5_pass -ne $true -or
    $research.export.final_gate.score -ne 'L' -or
    $research.export.onnx.fp32.sha256 -ne $expectedModelSha256 -or
    $research.export.onnx.fp32.bytes -ne $expectedModelBytes) {
    throw 'Sakura research manifest does not match the admitted research-only contract'
}
# The engine applies the gate with a compiled margin
# (sakura_rerank_proto::Selection::LOCAL_OVERRIDE_MARGIN); the worker refuses a
# runtime manifest whose selection differs from it.
$selectionMargin = [double]$research.export.final_gate.tau
if ($selectionMargin -ne 1.7) {
    throw 'Sakura research gate margin does not match the compiled selection contract'
}
if ([IO.FileInfo]::new($model).Length -ne $expectedModelBytes -or (Get-Sha256 $model) -ne $expectedModelSha256) {
    throw 'Sakura model bytes do not match the admitted FP32 export'
}
# Research.5 seed 20260814. Preserve the original research-only report.
# The product's MIT distribution decision is recorded separately below.
$continuationRoot = Join-Path $PSScriptRoot '..\models\sakura-continuation-research.5'
$continuation = Resolve-RequiredFile (Join-Path $continuationRoot 'model.onnx') 'Continuation model'
$reportPath = Resolve-RequiredFile (Join-Path $continuationRoot 'research-manifest.json') 'Continuation report'
if ((Get-Sha256 $reportPath) -cne $continuationReportSha256 -or
    [IO.FileInfo]::new($continuation).Length -ne $continuationBytes -or
    (Get-Sha256 $continuation) -cne $continuationSha256) {
    throw 'Continuation model or research report does not match the reviewed export'
}
$report = [IO.File]::ReadAllText($reportPath) | ConvertFrom-Json
$cutoff = [double]$report.rules.'20260814'.cutoff
if ($report.research_only -ne $true -or $report.previous -ne $false -or
    $report.onnx.'20260814' -cne $continuationSha256 -or $cutoff -ne 2.5841786861419678) {
    throw 'Continuation model and cutoff do not match the selected research.5 seed'
}
if ([IO.Directory]::Exists($output) -or [IO.File]::Exists($output)) {
    throw "staging output already exists: $output"
}

$modelDirectory = Join-Path $output 'neural\sakura-rerank-tiny-v1'
$licenseDirectory = Join-Path $output 'licenses'
[IO.Directory]::CreateDirectory($modelDirectory) | Out-Null
[IO.Directory]::CreateDirectory($licenseDirectory) | Out-Null
[IO.File]::Copy($worker, (Join-Path $output 'sakura_neural_worker.exe'), $false)
[IO.File]::Copy($runtime, (Join-Path $output 'onnxruntime.dll'), $false)
[IO.File]::Copy($model, (Join-Path $modelDirectory 'model.onnx'), $false)
[IO.File]::Copy($continuation, (Join-Path $modelDirectory 'continuation.onnx'), $false)
[IO.File]::Copy($runtimeLicense, (Join-Path $licenseDirectory 'onnxruntime-MIT.txt'), $false)
[IO.File]::Copy($runtimeNotices, (Join-Path $licenseDirectory 'onnxruntime-ThirdPartyNotices.txt'), $false)
[IO.File]::Copy($modelLicense, (Join-Path $licenseDirectory 'sakura-rerank-tiny-v1-MIT.txt'), $false)

$runtimeManifest = [ordered]@{
    schema_version = 1
    manifest_kind = 'sakura_rerank_runtime_model'
    status = 'release_experimental_gate_a_failed'
    model = [ordered]@{
        id = 'Sakura-Rerank-Tiny-v1-issue29-distilled'
        contract_version = 2
        format = 'onnx-fp32'
        opset = 18
    }
    selection = [ordered]@{
        rule = 'logit_margin_over_local_choice'
        margin = $selectionMargin
    }
    continuation = [ordered]@{
        id = 'Sakura-Rerank-Continuation-research.5'
        source_manifest_sha256 = $continuationReportSha256
        cutoff = $cutoff
        path = 'continuation.onnx'
        bytes = $continuationBytes
        sha256 = $continuationSha256
        artifact_distribution_authorized = $true
        license = 'MIT'
    }
    runtime = [ordered]@{
        name = 'onnxruntime'
        version = '1.28.0'
    }
    research = [ordered]@{
        source_manifest_sha256 = $expectedResearchManifestSha256
        gate_a_status = 'gate_a_failed'
        final_holdout_used = $false
        artifact_distribution_authorized = $true
        license = 'MIT'
    }
    files = @([ordered]@{
        path = 'model.onnx'
        bytes = $expectedModelBytes
        sha256 = $expectedModelSha256
    })
    raw_text_in_manifest = $false
    raw_stable_ids_in_manifest = $false
}
$manifestJson = ($runtimeManifest | ConvertTo-Json -Depth 6 -Compress) + "`n"
[IO.File]::WriteAllText(
    (Join-Path $modelDirectory 'manifest.json'),
    $manifestJson,
    [Text.UTF8Encoding]::new($false)
)

$payloadFiles = @(
    'sakura_neural_worker.exe',
    'onnxruntime.dll',
    'neural\sakura-rerank-tiny-v1\model.onnx',
    'neural\sakura-rerank-tiny-v1\manifest.json',
    'licenses\onnxruntime-MIT.txt',
    'licenses\onnxruntime-ThirdPartyNotices.txt',
    'licenses\sakura-rerank-tiny-v1-MIT.txt',
    'neural\sakura-rerank-tiny-v1\continuation.onnx'
)
$installerLines = [Collections.Generic.List[string]]::new()
$installerLines.Add('; Generated by scripts/stage-sakura-rerank.ps1. Do not edit.')
$installerLines.Add("#define NeuralPayloadCount $($payloadFiles.Count)")
for ($index = 0; $index -lt $payloadFiles.Count; $index++) {
    $relative = $payloadFiles[$index]
    $path = Join-Path $output $relative
    $item = [IO.FileInfo]::new($path)
    if (-not $item.Exists -or $item.Length -le 0) {
        throw "staged neural payload is missing or empty: $relative"
    }
    $installerLines.Add("#define NeuralPayload$($index)Path `"$relative`"")
    $installerLines.Add("#define NeuralPayload$($index)Bytes $($item.Length)")
    $installerLines.Add("#define NeuralPayload$($index)Sha256 `"$(Get-Sha256 $path)`"")
}
$installerLines.Add('#define NeuralModelLicense "MIT"')
$installerLines.Add('#define NeuralOnnxRuntimeVersion "1.28.0"')
[IO.File]::WriteAllText(
    (Join-Path $modelDirectory 'manifest.iss'),
    (($installerLines -join [Environment]::NewLine) + [Environment]::NewLine),
    [Text.UTF8Encoding]::new($false)
)

[ordered]@{
    status = 'staged-release-experimental'
    output = $output
    model_sha256 = $expectedModelSha256
    continuation_sha256 = $continuationSha256
    distribution_authorized = $true
    license = 'MIT'
    gate_a_status = 'gate_a_failed'
} | ConvertTo-Json -Compress
