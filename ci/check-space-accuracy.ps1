[CmdletBinding()]
param(
    [Parameter(Mandatory, ParameterSetName = 'Check')]
    [string]$ArtifactDirectory,

    [Parameter(Mandatory, ParameterSetName = 'SelfTest')]
    [switch]$SelfTest
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# A libtest filter that stops matching still exits successfully. Require both
# the announced count and the completed names, including the single-test case.
function Assert-SpaceTestRun {
    param([string[]]$RequiredNames, [string[]]$Lines)

    $counts = @()
    $passed = @()
    foreach ($line in $Lines) {
        if ($line -cmatch '^running (\d+) tests?$') {
            $counts += [int]$Matches[1]
        }
        if ($line -cmatch '^test (\S+) \.\.\. ok$') {
            $passed += $Matches[1]
        }
    }
    if ($counts.Count -ne 1 -or $counts[0] -ne $RequiredNames.Count -or
        $passed.Count -ne $RequiredNames.Count -or
        (Compare-Object -CaseSensitive $RequiredNames $passed)) {
        throw "Expected $($RequiredNames -join ', ') when running $($counts -join ',') tests. Passed [$($passed -join ', ')]."
    }
}

if ($SelfTest) {
    $required = @('first', 'second')
    Assert-SpaceTestRun $required @('running 2 tests', 'test second ... ok', 'test first ... ok')
    Assert-SpaceTestRun @('only') @('running 1 test', 'test only ... ok')
    foreach ($fixture in @(
        @('running 0 tests', 'test result: ok. 0 passed'),
        @('running 1 test', 'test first ... ok'),
        @('running 2 tests', 'test first ... ok', 'test other ... ok'),
        @('running 2 tests', 'test first ... ok', 'test first ... ok'),
        @('running 1 test', 'test first ... ok', 'test second ... ok')
    )) {
        try { Assert-SpaceTestRun $required $fixture }
        catch { continue }
        throw "Guard accepted an incomplete run [$($fixture -join ', ')]."
    }
    Write-Output 'PASS: Space accuracy test count and name guard'
    return
}

function Invoke-SpaceTestSuite {
    param([string]$TestTarget, [string[]]$RequiredNames)

    & "$PSScriptRoot/run-test-quiet.ps1" -Name "$TestTarget ($($RequiredNames.Count) required tests)" -Command {
        cargo test --release --locked -p sakura-engine --features dev-fixtures --test $TestTarget `
            -- --ignored --exact --format pretty --color never @RequiredNames |
            Tee-Object -Variable spaceTestOutput
        if ($global:LASTEXITCODE -eq 0) {
            Assert-SpaceTestRun $RequiredNames $spaceTestOutput
        }
    }
}

$dictionary = Get-Item -LiteralPath (Join-Path $ArtifactDirectory 'system.dic')
$report = Get-Content -LiteralPath (Join-Path $ArtifactDirectory 'dictionary-build.report.json') -Raw |
    ConvertFrom-Json
$expected = $report.artifacts.dictionary
if ($expected.file -cne $dictionary.Name -or $expected.bytes -ne $dictionary.Length -or
    $expected.sha256 -ine (Get-FileHash -LiteralPath $dictionary.FullName -Algorithm SHA256).Hash) {
    throw 'The system dictionary does not match the dictionary build report.'
}
if ($env:SAKURA_UPDATE_SPACE_SNAPSHOT) {
    throw 'Snapshot updates are forbidden during the Space accuracy check.'
}

$previousDictionary = $env:SAKURA_SYSTEM_DIC
try {
    $env:SAKURA_SYSTEM_DIC = $dictionary.FullName
    Invoke-SpaceTestSuite 'shipped_dictionary_ranking' @(
        'issue_505_quantity_paths_keep_registered_words_and_system_candidates'
        'issue_505_explicit_learning_still_beats_the_whole_adjective'
        'issue_505_quantity_and_phrase_selection_survives_commit'
        'issue_506_whole_path_survives_segment_operations'
        'issue_508_kana_first_selection_respects_authority'
        'issue_537_collocations_preserve_both_technical_and_ordinary_readings'
        'issue_537_spelling_and_particle_boundaries_survive_commit'
        'issue_537_homophones_keep_their_meaning_through_commit'
        'issue_537_spoken_counts_and_phrase_boundaries_survive_commit'
        'issue_537_context_clues_and_competing_meanings_survive_commit'
        'issue_537_other_interpretations_remain_on_the_first_page'
        'issue_537_loanword_aliases_keep_direct_spellings_and_compounds'
        'issue_537_technical_aliases_reach_prediction'
        'issue_537_yesterday_needs_a_destination_or_visit_clue'
        'issue_282_it_compounds_still_lead_after_the_yield'
        'issue_337_ordinary_kana_writings_keep_leading'
        'issue_94_kana_fragment_splices_leave_the_candidate_page'
        'issue_488_space_keeps_kana_after_a_particle'
        'first_space_uses_collocations_across_committed_particles'
        'first_space_split_collocation_coverage'
        'first_space_recalls_one_confirmed_homophone_in_a_fresh_session'
        'first_space_uses_dictionary_evidence_before_learning_a_homophone'
        'first_space_keeps_technical_nouns_after_an_it_commit'
        'first_space_distinguishes_stems_names_and_independent_characters'
        'first_space_uses_the_head_before_a_particle_and_the_edited_number'
        'first_space_interprets_a_suffix_after_a_literal_without_teaching_it'
        'first_space_uses_a_visible_unit_or_an_edited_stem_only_in_place'
        'first_space_on_an_erased_name_keeps_the_shape_of_the_spelling'
        'first_space_fused_kanji_spelling_keeps_endings_and_honors_kana'
        'first_space_collocations_do_not_teach_a_context_free_default'
        'first_space_collocations_respect_learning_navigation_and_settings'
        'issue_495_compounds_survive_first_space_and_enter'
        'issue_495_a_word_that_owns_the_reading_leads_the_splice'
        'issue_495_neighbouring_readings_keep_their_spelling'
        'issue_495_numbers_and_everyday_phrases_lead'
        'issue_495_phrases_next_to_the_rules_stay'
    )
    Invoke-SpaceTestSuite 'space_accuracy' @('issue_507_space_and_commit_match_snapshot')
}
finally {
    $env:SAKURA_SYSTEM_DIC = $previousDictionary
}
