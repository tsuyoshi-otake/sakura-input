[CmdletBinding()]
param(
    [ValidateSet('Check', 'Desktop', 'Headless')]
    [string]$Action = 'Check',

    [ValidateSet('all', 'settings', 'renderer')]
    [string]$Mode = 'all',

    [string]$EvidenceDirectory,

    [string]$Cargo = 'cargo'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repository = Split-Path $PSScriptRoot
$manifest = Get-Content -LiteralPath (Join-Path $repository '.github/desktop-test-inventory.json') -Raw |
    ConvertFrom-Json -AsHashtable
$classifications = @('desktop', 'desktop-worker', 'headless-worker', 'hardware', 'manual')
$suiteIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$targets = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)

if ($manifest.schema -ne 2 -or $manifest.suites.Count -eq 0) {
    throw 'Invalid desktop inventory schema or empty inventory'
}
foreach ($suite in $manifest.suites) {
    if ($suite.id -cnotmatch '^[a-z0-9-]+$' -or -not $suiteIds.Add($suite.id)) {
        throw "Invalid or duplicate desktop suite id: $($suite.id)"
    }
    if ($suite.mode -cnotin @('settings', 'renderer') -or $suite.kind -cnotin @('lib', 'bin', 'test') -or
        $suite.release -isnot [bool] -or $suite.groups.Count -eq 0) {
        throw "Invalid desktop suite: $($suite.id)"
    }
    if (-not $targets.Add("$($suite.package)/$($suite.kind)/$($suite.target)")) {
        throw "Duplicate desktop target: $($suite.id)"
    }
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($group in $suite.groups) {
        if ($group.classification -cnotin $classifications -or $group.tests.Count -eq 0) {
            throw "Invalid or empty test classification in $($suite.id): $($group.classification)"
        }
        if ($group.classification -in @('hardware', 'manual') -and
            [string]::IsNullOrWhiteSpace($group.reason)) {
            throw "Missing prerequisite or manual reason in $($suite.id): $($group.classification)"
        }
        foreach ($identity in $group.tests) {
            if ($identity -isnot [string] -or $identity -notmatch '^\w+(::\w+)*$' -or -not $names.Add($identity)) {
                throw "Invalid or duplicate test identity in $($suite.id): $identity"
            }
        }
    }
}

function Get-HarnessArguments($Suite) {
    '--locked', '-p', $Suite.package
    if ($Suite.release) { '--release' }
    switch ($Suite.kind) {
        'lib' { '--lib' }
        'bin' { '--bin', $Suite.target }
        'test' { '--test', $Suite.target }
    }
}

function Write-Evidence([string]$File, $Value) {
    if ($EvidenceDirectory) {
        $Value | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $EvidenceDirectory $File) -Encoding utf8
    }
}

function Invoke-CargoHarness([string]$Name, [string]$Log, [string[]]$Arguments) {
    $lines = [Collections.Generic.List[string]]::new()
    $proof = $null
    try {
        $proof = & "$PSScriptRoot/run-test-quiet.ps1" -Name $Name -Command {
            & $Cargo test @Arguments *>&1 | ForEach-Object {
                $line = [string]$_
                $lines.Add($line)
                $line
            }
        }
        if (@($proof).Count -ne 1 -or $proof -cne "PASS: $Name") {
            throw "Quiet test wrapper proof failed: $Name"
        }
        Write-Host $proof
    } catch {
        $lines | Write-Host
        throw
    } finally {
        if ($EvidenceDirectory) {
            $lines | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "$Log.cargo.raw.log") -Encoding utf8
            if ($proof) {
                $proof | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "$Log.wrapper.log") -Encoding utf8
            }
        }
    }
    $lines
}

$selected = @($manifest.suites | Where-Object { $Mode -in @('all', $_.mode) })
if ($selected.Count -eq 0) { throw "No desktop suites for mode $Mode" }

Push-Location -LiteralPath $repository
try {
    if ($Action -eq 'Check') {
        $metadataLines = & $Cargo metadata --locked --no-deps --format-version 1
        if ($LASTEXITCODE -ne 0) { throw "Cargo metadata failed (exit $LASTEXITCODE)" }
        $metadata = $metadataLines | ConvertFrom-Json
        Write-Evidence 'cargo-metadata.json' $metadata

        $observed = foreach ($suite in $selected) {
            $package = @($metadata.packages | Where-Object name -CEQ $suite.package)
            if ($package.Count -ne 1) { throw "Invalid Cargo package for $($suite.id): $($suite.package)" }
            $target = @($package[0].targets | Where-Object {
                $_.name -ceq $suite.target -and $_.kind -ccontains $suite.kind -and $_.test
            })
            if ($target.Count -ne 1) { throw "Invalid Cargo test target for $($suite.id): $($suite.target)" }

            $arguments = @(Get-HarnessArguments $suite) + @('--', '--list', '--ignored')
            $output = @(Invoke-CargoHarness "desktop inventory $($suite.id)" "list-$($suite.id)" $arguments)
            $names = @($output | ForEach-Object { if ($_ -cmatch '^(.+): test$') { $Matches[1] } })
            $summaries = @($output | Where-Object { $_ -cmatch '^\d+ tests?, \d+ benchmarks?$' })
            if ($summaries.Count -ne 1 -or $summaries[0] -cnotmatch "^$($names.Count) tests?, \d+ benchmarks?$" -or
                @($names | Sort-Object -CaseSensitive -Unique).Count -ne $names.Count) {
                throw "Incomplete or duplicate ignored test listing for $($suite.id)"
            }
            $expected = @($suite.groups | ForEach-Object { $_.tests })
            if ($names.Count -eq 0) {
                throw "Cargo listed no ignored tests for $($suite.id). Manifest expects: $($expected -join ', ')"
            }
            $delta = @(Compare-Object -CaseSensitive -ReferenceObject $expected -DifferenceObject $names)
            if ($delta.Count) {
                throw "Ignored inventory drift for $($suite.id) (<= manifest only; => Cargo only): $($delta | Out-String)"
            }
            Write-Host "$($suite.id): $($names.Count) classified ignored tests"
            [ordered]@{
                id = $suite.id; package = $suite.package; target = $suite.target; kind = $suite.kind
                release = $suite.release; tests = $names; groups = $suite.groups
            }
        }
        Write-Evidence 'inventory.json' ([ordered]@{
            schema = 2; commit = $env:GITHUB_SHA; mode = $Mode; suites = @($observed)
        })
        return
    }

    $accepted = if ($Action -eq 'Desktop') { @('desktop', 'desktop-worker') } else { @('headless-worker') }
    $plan = @(foreach ($suite in $selected) {
        foreach ($group in $suite.groups) {
            if ($group.classification -in $accepted) {
                foreach ($identity in $group.tests) {
                    [pscustomobject]@{ Suite = $suite; Identity = $identity; Classification = $group.classification }
                }
            }
        }
    })
    if ($plan.Count -eq 0) { throw "No $Action tests for mode $Mode" }
    if (@($plan | Where-Object Classification -in @('desktop-worker','headless-worker')).Count) {
        $worker = $env:SAKURA_PAD_SESSION_TEST_EXE
        if (-not $worker -or -not [IO.Path]::IsPathFullyQualified($worker) -or -not [IO.File]::Exists($worker)) {
            throw 'Set SAKURA_PAD_SESSION_TEST_EXE to the absolute path of the built Pad session worker'
        }
    }

    $results = [Collections.Generic.List[object]]::new()
    $report = [ordered]@{
        schema = 2; commit = $env:GITHUB_SHA; mode = $Mode; expected_count = $plan.Count; count = 0; results = @()
    }
    Write-Evidence 'results.json' $report
    Write-Host "Running $($plan.Count) $Action tests serially"
    $failures = [Collections.Generic.List[string]]::new()
    foreach ($test in $plan) {
        $suite = $test.Suite
        $identity = $test.Identity
        $sequence = $results.Count + 1
        $log = '{0:d3}-{1}' -f $sequence, ($identity -replace '[^A-Za-z0-9_.-]', '_')
        $arguments = @(Get-HarnessArguments $suite) +
            @($identity, '--', '--exact', '--ignored', '--show-output', '--test-threads=1')
        $started = [DateTime]::UtcNow
        $outcome = 'failed'
        $failure = $null
        try {
            $output = @(Invoke-CargoHarness "$Action $($suite.mode) $identity" $log $arguments)
            $exactLine = "test $identity ... ok"
            $summary = '^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; .+ finished in '
            if (@($output | Where-Object { $_ -ceq $exactLine }).Count -ne 1 -or
                @($output | Where-Object { $_ -cmatch $summary }).Count -ne 1) {
                throw "Expected exactly one passing test: $identity"
            }
            $outcome = 'passed'
        } catch {
            $failure = $_.Exception.Message
            $failures.Add("$identity ($failure)")
            Write-Host "FAIL: $identity ($failure)"
        } finally {
            try {
                $processLines = & "$PSScriptRoot/check-process-clean.ps1" -RepositoryRoot $repository *>&1
                if ($EvidenceDirectory) {
                    $processLines | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "$log.process-clean.log") -Encoding utf8
                }
                $processLines | Write-Host
                if ($LASTEXITCODE -ne 0) {
                    & "$PSScriptRoot/check-process-clean.ps1" -RepositoryRoot $repository -Terminate
                    & "$PSScriptRoot/check-process-clean.ps1" -RepositoryRoot $repository
                    throw "A test process required cleanup: $identity"
                }
            } catch {
                $outcome = 'process-cleanup-failed'
                $failure = $_.Exception.Message
                throw
            } finally {
                $results.Add([ordered]@{
                    sequence = $sequence; mode = $suite.mode; suite = $suite.id; identity = $identity
                    classification = $test.Classification; outcome = $outcome
                    failure = $failure
                    elapsed_seconds = ([DateTime]::UtcNow - $started).TotalSeconds
                })
                $report.count = $results.Count
                $report.results = $results.ToArray()
                Write-Evidence 'results.json' $report
            }
        }
    }
    if ($failures.Count) {
        throw "$($failures.Count) of $($plan.Count) $Action tests failed: $($failures -join '; ')"
    }
} finally {
    Pop-Location
}
