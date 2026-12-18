[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][string]$WorkDirectory
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot '..\models\mitsume'
$revision = '439969321d08f1a198bb0ce77cb933d98b35bd3f'
$cache = Join-Path $WorkDirectory "nano-$revision"
$root = Join-Path $OutputDirectory 'mitsume'
if (Test-Path -LiteralPath $root) { throw 'Expected a fresh Mitsume stage' }
[IO.Directory]::CreateDirectory((Join-Path $root 'nano')) | Out-Null
[IO.Directory]::CreateDirectory($cache) | Out-Null
foreach ($entry in [IO.File]::ReadAllLines((Join-Path $source 'runtime.sha256'))) {
    if ($entry -cnotmatch '^([a-f0-9]{64})  (sakura_nano_worker\.exe|nano/(config\.json|english\.dat|lexicon\.dict|model\.safetensors|vocab\.json))$') {
        throw 'Invalid Mitsume runtime pin'
    }
    $hash = $Matches[1]
    $path = $Matches[2]
    $dest = Join-Path $root $path
    if ($path -ceq 'sakura_nano_worker.exe') {
        [IO.File]::Copy((Join-Path $source $path), $dest)
    } else {
        $name = $Matches[3]
        $cached = Join-Path $cache $name
        if ([IO.File]::Exists($cached) -and (Get-FileHash -LiteralPath $cached).Hash -eq $hash) {
            [IO.File]::Copy($cached, $dest)
        } else {
            $url = "https://huggingface.co/sizumita/mitsume-v1-nano/resolve/$revision/$name"
            # curl handles 429 Retry-After and uses exponential backoff.
            Start-Sleep -Milliseconds (Get-Random -Minimum 25 -Maximum 300)
            & curl.exe --proto '=https' --proto-redir '=https' --fail --silent --show-error --location --max-time 180 --retry 3 --retry-max-time 360 --output $dest $url
            if ($LASTEXITCODE -ne 0) { throw "Could not stage Mitsume $name" }
            if ((Get-FileHash -LiteralPath $dest).Hash -eq $hash -and -not [IO.File]::Exists($cached)) {
                [IO.File]::Copy($dest, $cached)
            }
        }
    }
    if ((Get-FileHash -LiteralPath $dest).Hash -ne $hash) { throw "Mitsume integrity failure for $path" }
}
[IO.File]::Copy((Join-Path $source 'NOTICES.txt'), (Join-Path $root 'NOTICES.txt'))
