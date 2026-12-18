[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceModel,
    [Parameter(Mandatory)][string]$SourceResearchManifest,
    [switch]$Continuation
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$expectedModelSha256 = 'a58ebea1257cdc2507b02acb8b7e958181f05577fb629d7928eb1f02fe078686'
$expectedModelBytes = 7467219L
$expectedResearchManifestSha256 = '42fbc5af761194b01375dd71e6e34a71ea028a9d9f5337e4c861ee25cbaebed3'
$expectedResearchManifestBytes = 32864L
$directory = 'sakura-rerank-tiny-v1'
if ($Continuation) {
    $directory = 'sakura-continuation-research.5'
    $expectedModelSha256 = 'c16f4305d7db7e059545c9972e891ba68e3e897da1169ec49445fc0a3cf9f62e'
    $expectedModelBytes = 5449502L
    $expectedResearchManifestSha256 = '33e8d190b1f82b15e2893bdbbe3154b7a3c6c03d2bd30bad97b7155598236da3'
    $expectedResearchManifestBytes = 9291L
}

function Get-Sha256 {
    param([Parameter(Mandatory)][string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    try {
        $algorithm = [Security.Cryptography.SHA256]::Create()
        try {
            return ([BitConverter]::ToString($algorithm.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
        }
        finally {
            $algorithm.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }
}

function Resolve-ExpectedFile {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][long]$Bytes,
        [Parameter(Mandatory)][string]$Sha256,
        [Parameter(Mandatory)][string]$Description
    )
    $resolved = [IO.Path]::GetFullPath($Path)
    $item = [IO.FileInfo]::new($resolved)
    if (-not $item.Exists -or $item.Length -ne $Bytes -or (Get-Sha256 $resolved) -cne $Sha256) {
        throw "$Description does not match its reviewed bytes: $resolved"
    }
    return $resolved
}

$model = Resolve-ExpectedFile $SourceModel $expectedModelBytes $expectedModelSha256 'Sakura FP32 model'
$researchManifest = Resolve-ExpectedFile $SourceResearchManifest $expectedResearchManifestBytes $expectedResearchManifestSha256 'Sakura research manifest'
$repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$destination = Join-Path $repositoryRoot "models\$directory"
$modelDestination = Join-Path $destination 'model.onnx'
$manifestDestination = Join-Path $destination 'research-manifest.json'

if ([IO.File]::Exists($modelDestination) -or [IO.File]::Exists($manifestDestination)) {
    throw "release model destination already exists; refusing to overwrite reviewed bytes: $destination"
}
[IO.Directory]::CreateDirectory($destination) | Out-Null
[IO.File]::Copy($model, $modelDestination, $false)
[IO.File]::Copy($researchManifest, $manifestDestination, $false)

[ordered]@{
    status = 'imported'
    model = [ordered]@{ path = $modelDestination; bytes = $expectedModelBytes; sha256 = $expectedModelSha256 }
    research_manifest = [ordered]@{ path = $manifestDestination; bytes = $expectedResearchManifestBytes; sha256 = $expectedResearchManifestSha256 }
} | ConvertTo-Json -Depth 3 -Compress
