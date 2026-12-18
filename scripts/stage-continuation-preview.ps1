#Requires -Version 7.0
# Local experiment only (#521). Never invoke from release/installer staging.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateNotNullOrEmpty()][string]$Destination,
    [string]$Model = "$PSScriptRoot\..\models\sakura-continuation-research.5\model.onnx",
    [string]$BinDirectory = "$PSScriptRoot\..\target\x86_64-pc-windows-msvc\release",
    [string]$RuntimeDirectory = "$PSScriptRoot\..\artifacts\release\neural-payload",
    [string]$Dictionary = "$PSScriptRoot\..\artifacts\release\system.dic"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$expectedModel = 'c16f4305d7db7e059545c9972e891ba68e3e897da1169ec49445fc0a3cf9f62e'
$expectedRuntime = '18370C375F07357FA5874344A9D9AC17E6B6FE1EB18B1DD209D79483B4470257'

function Get-PreviewDestination {
    $path = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($Destination, $PWD.ProviderPath))
    if ($path -notmatch '^[a-z]:\\' -or $path.Substring(3) -match ':|[. ](\\|$)') {
        throw 'Use a local drive path for the preview.'
    }
    if ([IO.Directory]::Exists($path) -or [IO.File]::Exists($path)) {
        throw 'Preview destination already exists.'
    }
    $parentPath = [IO.Directory]::GetParent($path)
    if ($null -eq $parentPath -or -not $parentPath.Exists) {
        throw 'Create the preview parent directory first.'
    }

    $repo = [IO.Directory]::GetParent($PSScriptRoot).FullName
    $protected = @("$repo\artifacts\release", "$repo\installer", "$repo\target\x86_64-pc-windows-msvc\release",
                   $env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:ProgramW6432, $env:SystemRoot)
    foreach ($root in $protected) {
        if ($root -and ($path -eq $root -or $path.StartsWith("$root\", [StringComparison]::OrdinalIgnoreCase))) {
            throw 'Choose a preview destination outside release and installation trees.'
        }
    }
    # Check ancestors in their original spelling, without resolving through junctions.
    for ($dir = $parentPath; $null -ne $dir; $dir = $dir.Parent) {
        if (($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            [IO.File]::Exists((Join-Path $dir.FullName 'sakura_engine.exe')) -or
            [IO.File]::Exists((Join-Path $dir.FullName 'sakura_neural_worker.exe'))) {
            throw 'Preview cannot be staged under a reparse point or another Sakura runtime.'
        }
    }
    return $path
}

function Invoke-PreviewProbe {
    param([string]$Executable, [string[]]$Arguments)
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $stage $Executable))
    $start.WorkingDirectory = $stage
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.Environment['LOCALAPPDATA'] = $profilePath
    $start.Environment['SAKURA_DICTIONARY'] = Join-Path $stage 'dict\system.dic'
    $start.Environment['SAKURA_USER_DICTIONARY'] = Join-Path $profilePath 'user.tsv'
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $child = [Diagnostics.Process]::Start($start)
    try {
        # Both probes return a single short line. Bound the output and the entire wait.
        $buffer = [char[]]::new(4096)
        $count = 0
        do {
            $read = $child.StandardOutput.ReadAsync($buffer, $count, $buffer.Length - $count)
            $remaining = 15000 - [int]$timer.ElapsedMilliseconds
            if ($remaining -le 0 -or -not $read.Wait($remaining)) { throw "$Executable probe timed out." }
            $count += $read.Result
            if ($count -eq $buffer.Length) { throw "$Executable probe output exceeded its bound." }
        } while ($read.Result -gt 0)
        $remaining = 15000 - [int]$timer.ElapsedMilliseconds
        if ($remaining -le 0 -or -not $child.WaitForExit($remaining)) { throw "$Executable probe timed out." }
        if ($child.ExitCode -ne 0) { throw "$Executable probe failed. Build the preview binaries first." }
        return [string]::new($buffer, 0, $count).TrimEnd([char[]]"`r`n")
    } finally {
        try {
            if (-not $child.HasExited) {
                $child.Kill($true)
                if (-not $child.WaitForExit(2000)) { throw "$Executable failed to exit after termination." }
            }
        } finally {
            $child.Dispose()
        }
    }
}

$target = Get-PreviewDestination
$parent = [IO.Path]::GetDirectoryName($target)
$name = '.sakura-preview-' + [guid]::NewGuid().ToString('N')
$stage = Join-Path $parent $name
$profilePath = Join-Path $stage 'probe-profile'
$modelPath = Join-Path $stage 'neural\sakura-continuation-research.5'
$files = [ordered]@{
    'sakura_engine.exe' = Join-Path $BinDirectory 'sakura_engine.exe'
    'sakura_rerank_preview.exe' = Join-Path $BinDirectory 'sakura_rerank_preview.exe'
    'sakura_neural_worker.exe' = Join-Path $BinDirectory 'sakura_neural_worker.exe'
    'onnxruntime.dll' = Join-Path $RuntimeDirectory 'onnxruntime.dll'
    'dict\system.dic' = $Dictionary
    'neural\sakura-continuation-research.5\model.onnx' = $Model
}

# Publish by a sibling rename only after both binaries and the staged bytes pass.
$owned = $false
try {
    New-Item -ItemType Directory -Path $parent -Name $name -ErrorAction Stop | Out-Null
    $owned = $true
    [IO.Directory]::CreateDirectory($modelPath) | Out-Null
    [IO.Directory]::CreateDirectory((Join-Path $stage 'dict')) | Out-Null
    [IO.Directory]::CreateDirectory($profilePath) | Out-Null
    foreach ($item in $files.GetEnumerator()) {
        $source = [IO.Path]::GetFullPath($item.Value, $PWD.ProviderPath)
        if (-not [IO.File]::Exists($source)) { throw "Missing input for $($item.Key)." }
        $copy = Join-Path $stage $item.Key
        [IO.File]::Copy($source, $copy, $false)
        # A read-only source must not prevent removal of a failed staging copy.
        [IO.File]::SetAttributes($copy, [IO.FileAttributes]::Normal)
    }
    $stagedModel = Join-Path $modelPath 'model.onnx'
    if ([IO.FileInfo]::new($stagedModel).Length -ne 5449502 -or
        (Get-FileHash -LiteralPath $stagedModel -Algorithm SHA256).Hash -ne $expectedModel) {
        throw 'Preview model does not match the selected research.5 export.'
    }
    if ((Get-FileHash -LiteralPath (Join-Path $stage 'onnxruntime.dll') -Algorithm SHA256).Hash -ne $expectedRuntime) {
        throw 'Preview ONNX Runtime DLL digest mismatch.'
    }
    $engine = Invoke-PreviewProbe 'sakura_engine.exe' @('--probe-continuation-preview')
    if ($engine -cne 'continuation-preview-5') { throw 'Engine lacks continuation-preview support.' }
    $json = Invoke-PreviewProbe 'sakura_neural_worker.exe' @('--preview-probe', '--model-dir', $modelPath)
    $probe = ConvertFrom-Json -InputObject $json -AsHashtable -NoEnumerate
    if ($probe -isnot [Collections.IDictionary] -or $probe.status -isnot [string] -or
        $probe.status -cne 'local_research_only' -or $probe.model_sha256 -isnot [string] -or
        $probe.model_sha256 -ne $expectedModel) {
        throw 'Worker did not confirm the selected local preview.'
    }
    [IO.Directory]::Delete($profilePath, $true)
    [IO.Directory]::Move($stage, $target)
    $owned = $false
    Write-Output $target
} finally {
    if ($owned -and [IO.Path]::GetDirectoryName($stage) -eq $parent -and
        [IO.Path]::GetFileName($stage) -ceq $name -and [IO.Directory]::Exists($stage)) {
        [IO.Directory]::Delete($stage, $true)
    }
}
