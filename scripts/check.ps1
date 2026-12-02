<#
.SYNOPSIS
Unified change-aware verification command for Genshin-Helper.

.DESCRIPTION
Selects the checks required for the current change set (diff against -Base plus
staged, unstaged, and untracked working-tree files), executes independent checks
in parallel stages (or one by one with -Serial), fails fast by stopping running
siblings and marking unstarted checks NOT RUN, buffers concurrent output so check
blocks never interleave, and prints a canonical summary ending with `RESULT: PASS`
or `RESULT: FAIL (<check>)`.

Works identically in the main checkout and in any git worktree: when gitignored
files (.cargo/config.toml, .venv\Scripts\python.exe, data\, scratch\qa_sessions\,
scratch\web_scenario_all.json) are absent from the current worktree, they are
resolved automatically from the main checkout reported by `git worktree list`.

Canonical check order & default parallel schedule:
  Stage 1 (parallel): guards, audit, ext-i18n, multimap-unit
  Stage 2 (serial):   clippy
  Stage 3 (alone):    nextest (isolated for real WH_KEYBOARD_LL/WH_MOUSE_LL hooks)
  Stage 4 (parallel): Track A [frames -> blackbox -> qa] || Track B [provider-fixtures -> ext-smoke]
  Stage 5 (alone):    web-bench
  Stage 6 (alone):    provider-live

Additional parameters:
  -QaOnly <session>
      Filter `gh-sim qa` to one or more session names. May be passed multiple
      times (`-QaOnly sess_A -QaOnly sess_B`) or comma-separated
      (`-QaOnly sess_A,sess_B`). Passed through to `gh-sim qa` as repeatable
      `--only <session>`.
  -History [N]
      Print the last N recorded runs (default 10) from
      `%LOCALAPPDATA%\GenshinHelperDev\check_history.jsonl` and exit.

.PARAMETER Base
Base git ref used to compute the merge-base for changed-file detection and guard
comparisons. Default: `main`. On `main` itself this checks uncommitted changes.

.PARAMETER Tier
Selection tier: `auto` (default, path-based selection) or `full` (every check
except `web-bench` and `provider-live`; add `-WebBench` / `-ProviderLive` to include them).

.PARAMETER Checks
Explicit comma-separated list (or array) of check names to run in the fixed
order, ignoring path-based selection.

.PARAMETER AllowBaselineChange
Permit changes to `tests/qa_baseline.json` or `tests/verified_gt.json` vs -Base.
Use only with explicit user approval; usage is always logged.

.PARAMETER WebBench
Include `web-bench` (requires port 8765 to be free; close GenshinHelper first).

.PARAMETER ProviderLive
Include `provider-live` (runs `tests/provider_live_smoke.mjs` against live AppSample, Kongying v3, and HoYoLAB in headless Chromium; requires network).

.PARAMETER DryRun
Print the selection plan only (`<name>: selected (<reason>)` or
`<name>: not selected`) without executing any checks.

.PARAMETER NormalPriority
Run every check at normal process priority. By default only the child processes
of CPU-heavy checks (`clippy`, `nextest`, `frames`, `qa`) run at BelowNormal
priority (coordinator and browser-track checks stay Normal), so games and other
apps keep the CPU first. Results are identical either way; only scheduling changes.

.PARAMETER Serial
Run selected checks strictly one by one in canonical order (disables parallel
stages).

.PARAMETER SelfTest
Run built-in unit tests for path selection, guards, config parsing, parallel
scheduling, fail-fast cancellation, priority isolation, output buffering,
history logging, and `-Serial` equivalence without invoking external build/test
tools. Prints `SELFTEST PASS` or `SELFTEST FAIL`.

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -DryRun -Base main
Show which checks would run for the current changes relative to main.

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -Base main
Run the auto-selected checks for the current changes.

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -Checks guards,clippy,nextest -Base main
Run guards, clippy, and nextest explicitly in fixed order.

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -Checks qa -QaOnly sess_20261127_011805 -Base main
Run only the specified QA session (repeatable: -QaOnly sess_A -QaOnly sess_B).

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -Tier full -Base main
Run every offline/automated check except web-bench and provider-live.

.EXAMPLE
pwsh -NoProfile -File scripts/check.ps1 -SelfTest
Run the script's self-test suite.
#>

param(
    [string]$Base = 'main',
    [ValidateSet('auto', 'full')]
    [string]$Tier = 'auto',
    [string[]]$Checks = @(),
    [switch]$AllowBaselineChange,
    [switch]$WebBench,
    [switch]$ProviderLive,
    [switch]$DryRun,
    [switch]$SelfTest,
    [switch]$PruneWorktreeTargets,
    [switch]$NormalPriority,
    [switch]$Serial
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$script:CheckOrder = @(
    'guards'
    'audit'
    'ext-i18n'
    'multimap-unit'
    'clippy'
    'nextest'
    'frames'
    'provider-fixtures'
    'ext-smoke'
    'blackbox'
    'qa'
    'web-bench'
    'provider-live'
)

$script:ProtectedBaselineFiles = @(
    'tests/qa_baseline.json'
    'tests/verified_gt.json'
)

# Constructed via concatenation so static source scanners do not mistake the
# guard pattern itself for an added Rust ignored-test attribute.
$script:RustIgnoreAttr = '#[' + 'ignore'

function Parse-ExtraArgs {
    param([object[]]$RawArgs = @())

    $qaOnlyList = New-Object System.Collections.Generic.List[string]
    $qaJobs = 0
    $qaNoCache = $false
    $showHistory = $false
    $historyCount = 10
    $i = 0
    while ($i -lt $RawArgs.Count) {
        $token = [string]$RawArgs[$i]
        if ($token -match '^(?i)-QaOnly:(.+)$') {
            foreach ($part in ($Matches[1] -split ',')) {
                $trimmed = $part.Trim()
                if ($trimmed.Length -gt 0) {
                    $qaOnlyList.Add($trimmed)
                }
            }
            $i++
            continue
        }
        if ($token -ieq '-QaOnly') {
            if (($i + 1) -ge $RawArgs.Count) {
                throw 'Missing value for parameter -QaOnly.'
            }
            $val = $RawArgs[$i + 1]
            if ($val -is [System.Array]) {
                foreach ($item in $val) {
                    foreach ($part in ([string]$item -split ',')) {
                        $trimmed = $part.Trim()
                        if ($trimmed.Length -gt 0) {
                            $qaOnlyList.Add($trimmed)
                        }
                    }
                }
            } else {
                foreach ($part in ([string]$val -split ',')) {
                    $trimmed = $part.Trim()
                    if ($trimmed.Length -gt 0) {
                        $qaOnlyList.Add($trimmed)
                    }
                }
            }
            $i += 2
            continue
        }
        if ($token -match '^(?i)-QaJobs:(.+)$') {
            $parsedJobs = 0
            if (-not [int]::TryParse($Matches[1].Trim(), [ref]$parsedJobs) -or $parsedJobs -lt 1) {
                throw "Invalid value for -QaJobs: $($Matches[1]) (expected positive integer)"
            }
            $qaJobs = $parsedJobs
            $i++
            continue
        }
        if ($token -ieq '-QaJobs') {
            if (($i + 1) -ge $RawArgs.Count) {
                throw 'Missing value for parameter -QaJobs.'
            }
            $parsedJobs = 0
            $rawVal = [string]$RawArgs[$i + 1]
            if (-not [int]::TryParse($rawVal.Trim(), [ref]$parsedJobs) -or $parsedJobs -lt 1) {
                throw "Invalid value for -QaJobs: $rawVal (expected positive integer)"
            }
            $qaJobs = $parsedJobs
            $i += 2
            continue
        }
        if ($token -ieq '-QaNoCache') {
            $qaNoCache = $true
            $i++
            continue
        }
        if ($token -match '^(?i)-History:(.+)$') {
            $parsedHistory = 0
            $rawHist = $Matches[1].Trim()
            if (-not [int]::TryParse($rawHist, [ref]$parsedHistory) -or $parsedHistory -lt 1) {
                throw "Invalid value for -History: $rawHist (expected positive integer)"
            }
            $showHistory = $true
            $historyCount = $parsedHistory
            $i++
            continue
        }
        if ($token -ieq '-History') {
            $showHistory = $true
            if (($i + 1) -lt $RawArgs.Count) {
                $nextToken = [string]$RawArgs[$i + 1]
                if ($nextToken -notmatch '^-' -or $nextToken -match '^-\d+$') {
                    $parsedHistory = 0
                    if (-not [int]::TryParse($nextToken.Trim(), [ref]$parsedHistory) -or $parsedHistory -lt 1) {
                        throw "Invalid value for -History: $nextToken (expected positive integer)"
                    }
                    $historyCount = $parsedHistory
                    $i += 2
                    continue
                }
            }
            $historyCount = 10
            $i++
            continue
        }
        throw "Unknown argument: $token"
    }

    return [PSCustomObject]@{
        QaOnly       = @($qaOnlyList.ToArray())
        QaJobs       = $qaJobs
        QaNoCache    = $qaNoCache
        ShowHistory  = $showHistory
        HistoryCount = $historyCount
    }
}

function Normalize-CheckNames {
    param([string[]]$RawChecks = @())

    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    $result = New-Object System.Collections.Generic.List[string]
    foreach ($entry in $RawChecks) {
        if ($null -eq $entry) { continue }
        foreach ($part in ($entry -split ',')) {
            $name = $part.Trim().ToLowerInvariant()
            if ($name.Length -eq 0) { continue }
            if ($script:CheckOrder -notcontains $name) {
                throw "Unknown check '$name'. Valid checks: $($script:CheckOrder -join ', ')"
            }
            if ($seen.Add($name)) {
                $result.Add($name)
            }
        }
    }
    return $result.ToArray()
}

function Normalize-RepoPath {
    param([string]$Path)

    if ([string]::IsNullOrWhiteSpace($Path)) {
        return ''
    }
    $norm = $Path.Trim() -replace '\\', '/'
    $norm = $norm -replace '^(\./)+', ''
    return $norm
}

function Format-MatchReason {
    param([string[]]$MatchedPaths)

    if ($MatchedPaths.Count -eq 0) {
        return ''
    }
    if ($MatchedPaths.Count -le 2) {
        return ($MatchedPaths -join ', ')
    }
    $head = $MatchedPaths[0..1] -join ', '
    $extra = $MatchedPaths.Count - 2
    return "$head (+$extra more)"
}

function Select-CheckPlan {
    param(
        [string[]]$ChangedPaths = @(),
        [ValidateSet('auto', 'full')]
        [string]$Tier = 'auto',
        [string[]]$ExplicitChecks = @(),
        [switch]$WebBench,
        [switch]$ProviderLive
    )

    $normalizedSet = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    $normalizedPaths = New-Object System.Collections.Generic.List[string]
    foreach ($p in $ChangedPaths) {
        $n = Normalize-RepoPath -Path $p
        if ($n.Length -gt 0 -and $normalizedSet.Add($n)) {
            $normalizedPaths.Add($n)
        }
    }
    $paths = @($normalizedPaths.ToArray())

    $extMatches = @($paths | Where-Object { $_ -like 'extension/*' })
    # tests/verify_i18n_and_ext_v5.py also checks the desktop bundles in assets/locales.
    $extI18nMatches = @(
        $paths | Where-Object {
            $_ -like 'extension/*' -or
            $_ -like 'assets/locales/*' -or
            $_ -eq 'tests/verify_i18n_and_ext_v5.py'
        }
    )
    $multimapUnitMatches = @(
        $paths | Where-Object {
            $_ -like 'extension/*' -or
            $_ -eq 'tests/multimap_unit.mjs' -or
            $_ -like 'tests/fixtures/multimap/*' -or
            $_ -eq 'rust/crates/gh-core/src/map_bridge.rs'
        }
    )
    $providerFixturesMatches = @(
        $paths | Where-Object {
            $_ -like 'extension/*' -or
            $_ -eq 'tests/provider_dom_fixtures.mjs' -or
            $_ -like 'tests/fixtures/providers/*' -or
            $_ -like 'tests/fixtures/multimap/*'
        }
    )
    $extSmokeMatches = @(
        $paths | Where-Object {
            $_ -like 'extension/*' -or
            $_ -eq 'tests/extension_browser_smoke.mjs' -or
            $_ -eq 'tests/extension_dom_fixtures.mjs' -or
            $_ -like 'tests/fixtures/hoyolab_popup/*'
        }
    )
    # assets/** files are compiled into the crates (include_str!/include_bytes!: locales,
    # category aliases, tray icons, zoom thumb template), so they need the Rust checks too.
    $rustMatches = @($paths | Where-Object { $_ -like 'rust/*' -or $_ -like 'assets/*' })
    $framesMatches = @(
        $paths | Where-Object {
            $_ -like 'rust/crates/gh-sim/*' -or
            $_ -eq 'rust/crates/gh-core/src/ui_layout.rs' -or
            $_ -like 'rust/crates/gh-cv/*' -or
            $_ -eq 'assets/zoom_thumb_template.png' -or
            $_ -like 'tests/frame_fixtures/*'
        }
    )
    $blackboxMatches = @(
        $paths | Where-Object {
            $_ -like 'rust/crates/gh-net/*' -or
            $_ -like 'rust/crates/gh-app/*' -or
            $_ -eq 'tests/test_blackbox_contracts.py' -or
            $_ -like 'tests/blackbox_contracts/*'
        }
    )
    # Files replay never executes: the binary entry point and the config watcher (main.rs only),
    # the minimap recorder (replay leaves AppState::minimap_recorder None), the cross-map
    # importer, and the translator (toast text only; nextest covers it). diagnostics.rs,
    # log_buffer.rs and updater.rs stay in: replay builds a DiagnosticManager, reads diagnostic
    # bundles, replays Alt+F12 and constructs AppUpdater. Keep every other file enabled.
    $qaExcludedPaths = @(
        'rust/crates/gh-app/src/config_watcher.rs'
        'rust/crates/gh-app/src/main.rs'
        'rust/crates/gh-app/src/minimap_recorder.rs'
        'rust/crates/gh-core/src/cross_map_import.rs'
        'rust/crates/gh-core/src/i18n.rs'
    )
    $qaMatches = @(
        $paths | Where-Object {
            ($_ -notin $qaExcludedPaths) -and (
                $_ -like 'rust/crates/gh-cv/*' -or
                $_ -like 'rust/crates/gh-core/*' -or
                $_ -like 'rust/crates/gh-app/*' -or
                $_ -like 'rust/crates/gh-sim/*' -or
                $_ -like 'rust/crates/gh-net/src/hd_assets*' -or
                $_ -eq 'rust/crates/gh-win32/src/win_ocr.rs' -or
                $_ -eq 'assets/zoom_thumb_template.png' -or
                $_ -eq 'tests/qa_baseline.json' -or
                $_ -eq 'tests/verified_gt.json' -or
                $_ -like 'tests/scenarios/*'
            )
        }
    )
    $webBenchRecommendMatches = @(
        $paths | Where-Object {
            $_ -like 'extension/*' -or
            $_ -like 'rust/crates/gh-net/src/sync_server*' -or
            $_ -eq 'rust/crates/gh-app/src/tracking_loop.rs' -or
            $_ -eq 'rust/crates/gh-app/src/callbacks.rs'
        }
    )

    $explicitList = @(Normalize-CheckNames -RawChecks $ExplicitChecks)
    $plan = New-Object System.Collections.Generic.List[object]

    foreach ($name in $script:CheckOrder) {
        $selected = $false
        $reason = ''

        if ($explicitList.Count -gt 0) {
            if ($explicitList -contains $name) {
                $selected = $true
                $reason = 'explicit -Checks'
            }
        } elseif ($Tier -eq 'full') {
            if ($name -eq 'web-bench') {
                if ($WebBench) {
                    $selected = $true
                    $reason = '-WebBench'
                }
            } elseif ($name -eq 'provider-live') {
                if ($ProviderLive) {
                    $selected = $true
                    $reason = '-ProviderLive'
                }
            } else {
                $selected = $true
                $reason = 'tier full'
            }
        } else {
            switch ($name) {
                'guards' {
                    $selected = $true
                    $reason = 'always'
                }
                'audit' {
                    $selected = $true
                    $reason = 'always'
                }
                'ext-i18n' {
                    if ($extI18nMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $extI18nMatches
                    }
                }
                'multimap-unit' {
                    if ($multimapUnitMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $multimapUnitMatches
                    }
                }
                'clippy' {
                    if ($rustMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $rustMatches
                    }
                }
                'nextest' {
                    if ($rustMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $rustMatches
                    }
                }
                'frames' {
                    if ($framesMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $framesMatches
                    }
                }
                'provider-fixtures' {
                    if ($providerFixturesMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $providerFixturesMatches
                    }
                }
                'ext-smoke' {
                    if ($extSmokeMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $extSmokeMatches
                    }
                }
                'blackbox' {
                    if ($blackboxMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $blackboxMatches
                    }
                }
                'qa' {
                    if ($qaMatches.Count -gt 0) {
                        $selected = $true
                        $reason = Format-MatchReason -MatchedPaths $qaMatches
                    }
                }
                'web-bench' {
                    if ($WebBench) {
                        $selected = $true
                        $reason = '-WebBench'
                    }
                }
                'provider-live' {
                    if ($ProviderLive) {
                        $selected = $true
                        $reason = '-ProviderLive'
                    }
                }
            }
        }

        $plan.Add([PSCustomObject]@{
            Name     = $name
            Selected = $selected
            Reason   = $reason
        })
    }

    $webBenchSelected = [bool](($plan | Where-Object { $_.Name -eq 'web-bench' } | Select-Object -First 1).Selected)
    $recommendWebBench = ($explicitList.Count -eq 0) -and ($Tier -eq 'auto') -and (-not $webBenchSelected) -and ($webBenchRecommendMatches.Count -gt 0)

    return [PSCustomObject]@{
        Plan              = @($plan.ToArray())
        ChangedPaths      = $paths
        RecommendWebBench = $recommendWebBench
        WebBenchMatches   = $webBenchRecommendMatches
    }
}

function Evaluate-Guards {
    param(
        [bool]$RustTargetExists,
        [int]$BaseIgnoreCount,
        [int]$CurrentIgnoreCount,
        [string[]]$ChangedBaselineFiles = @(),
        [switch]$AllowBaselineChange
    )

    $errors = New-Object System.Collections.Generic.List[string]
    $notes = New-Object System.Collections.Generic.List[string]

    if ($RustTargetExists) {
        $errors.Add('rust/target must not exist (keep Cargo target-dir outside rust/target).')
    }

    if ($CurrentIgnoreCount -gt $BaseIgnoreCount) {
        $delta = $CurrentIgnoreCount - $BaseIgnoreCount
        $errors.Add("$($script:RustIgnoreAttr) count under rust/**/*.rs increased: current=$CurrentIgnoreCount > base=$BaseIgnoreCount (+$delta).")
    } else {
        $notes.Add("$($script:RustIgnoreAttr) count under rust/**/*.rs: current=$CurrentIgnoreCount, base=$BaseIgnoreCount (ok).")
    }

    $normBaseline = @(
        $ChangedBaselineFiles |
            ForEach-Object { Normalize-RepoPath -Path $_ } |
            Where-Object { $_ -in $script:ProtectedBaselineFiles } |
            Select-Object -Unique
    )

    if ($AllowBaselineChange) {
        $notes.Add('-AllowBaselineChange was used (must only be used with explicit user approval).')
    }

    if ($normBaseline.Count -gt 0) {
        if ($AllowBaselineChange) {
            $notes.Add("Baseline/GT change(s) permitted via -AllowBaselineChange: $($normBaseline -join ', ').")
        } else {
            $errors.Add("Protected baseline/GT file(s) changed vs base ref: $($normBaseline -join ', '). Pass -AllowBaselineChange only with explicit user approval.")
        }
    } else {
        $notes.Add('Protected baseline/GT files unchanged vs base ref (ok).')
    }

    return [PSCustomObject]@{
        Passed = ($errors.Count -eq 0)
        Errors = @($errors.ToArray())
        Notes  = @($notes.ToArray())
    }
}

function Count-RustIgnoreInDir {
    param([string]$RustDir)

    if (-not (Test-Path -LiteralPath $RustDir -PathType Container)) {
        return 0
    }
    $targetPrefix = (Join-Path $RustDir 'target') + [System.IO.Path]::DirectorySeparatorChar
    $count = 0
    $files = Get-ChildItem -LiteralPath $RustDir -Filter '*.rs' -Recurse -File -ErrorAction SilentlyContinue
    foreach ($f in $files) {
        if ($f.FullName.StartsWith($targetPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        $content = [System.IO.File]::ReadAllText($f.FullName, [System.Text.Encoding]::UTF8)
        $count += [regex]::Matches($content, [regex]::Escape($script:RustIgnoreAttr)).Count
    }
    return $count
}

function Count-RustIgnoreAtRef {
    param(
        [string]$RepoRoot,
        [string]$Ref
    )

    $output = @(& git -C $RepoRoot grep -F -o $script:RustIgnoreAttr $Ref -- 'rust/*.rs' 2>&1)
    $rc = $LASTEXITCODE
    if ($rc -eq 1) {
        return 0
    }
    if ($rc -ne 0) {
        throw "git grep failed for ref '$Ref' (exit $rc): $($output -join "`n")"
    }
    $nonEmpty = @($output | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) })
    return $nonEmpty.Count
}

function Read-CargoConfigValues {
    param([string]$ConfigPath)

    $targetDir = $null
    $linker = $null
    if (-not (Test-Path -LiteralPath $ConfigPath -PathType Leaf)) {
        return [PSCustomObject]@{
            TargetDir = $null
            Linker    = $null
        }
    }

    $section = ''
    $lines = [System.IO.File]::ReadAllLines($ConfigPath, [System.Text.Encoding]::UTF8)
    foreach ($rawLine in $lines) {
        $line = $rawLine.Trim()
        if ($line.Length -eq 0 -or $line.StartsWith('#')) {
            continue
        }
        if ($line -match '^\[([^\]]+)\]') {
            $section = ($Matches[1].Trim() -replace '["'']', '')
            continue
        }
        if ($line -match '^([A-Za-z0-9_-]+)\s*=\s*(?:"((?:[^"\\]|\\.)*)"|''([^'']*)'')') {
            $key = $Matches[1].Trim()
            $val = if ($null -ne $Matches[2] -and $Matches[2].Length -gt 0 -or $line -match '=\s*"') {
                $Matches[2] -replace '\\\\', '\' -replace '\\"', '"'
            } else {
                $Matches[3]
            }
            if ($section -eq 'build' -and $key -eq 'target-dir') {
                $targetDir = $val
            } elseif ($section -eq 'target.x86_64-pc-windows-msvc' -and $key -eq 'linker') {
                $linker = $val
            }
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($targetDir) -and -not [System.IO.Path]::IsPathRooted($targetDir)) {
        $configRepoRoot = Split-Path -Path (Split-Path -Path $ConfigPath -Parent) -Parent
        $targetDir = [System.IO.Path]::GetFullPath((Join-Path $configRepoRoot $targetDir))
    }

    return [PSCustomObject]@{
        TargetDir = $targetDir
        Linker    = $linker
    }
}

function Resolve-MainCheckout {
    param([string]$RepoRoot)

    $lines = @(& git -C $RepoRoot worktree list --porcelain 2>$null)
    if ($LASTEXITCODE -eq 0) {
        foreach ($line in $lines) {
            $s = [string]$line
            if ($s.StartsWith('worktree ')) {
                $wt = $s.Substring('worktree '.Length).Trim()
                if ($wt.Length -gt 0) {
                    return [System.IO.Path]::GetFullPath($wt)
                }
            }
        }
    }
    return [System.IO.Path]::GetFullPath($RepoRoot)
}

function Resolve-FallbackPath {
    param(
        [string]$RepoRoot,
        [string]$MainCheckout,
        [string]$RelativePath,
        [ValidateSet('Leaf', 'Container')]
        [string]$PathType
    )

    $localCandidate = Join-Path $RepoRoot $RelativePath
    if (Test-Path -LiteralPath $localCandidate -PathType $PathType) {
        return [System.IO.Path]::GetFullPath($localCandidate)
    }
    if (-not [string]::IsNullOrWhiteSpace($MainCheckout)) {
        $mainCandidate = Join-Path $MainCheckout $RelativePath
        if (Test-Path -LiteralPath $mainCandidate -PathType $PathType) {
            return [System.IO.Path]::GetFullPath($mainCandidate)
        }
    }
    return $null
}

function Get-WorktreeTargetName {
    param([string]$RepoRoot)
    $full = [System.IO.Path]::GetFullPath($RepoRoot).TrimEnd('\')
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($full.ToLowerInvariant()))).Replace('-', '').Substring(0, 8).ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
    $leaf = (Split-Path -Path $full -Leaf).ToLowerInvariant() -replace '[^a-z0-9._-]', '_'
    if ($leaf.Length -gt 48) { $leaf = $leaf.Substring(0, 48) }
    return "$leaf-$hash"
}

function Resolve-CheckEnvironment {
    param([string]$RepoRoot)

    $fullRepoRoot = [System.IO.Path]::GetFullPath($RepoRoot)
    $mainCheckout = Resolve-MainCheckout -RepoRoot $fullRepoRoot

    $localCargoConfig = Join-Path $fullRepoRoot '.cargo\config.toml'
    $mainCargoConfig = Join-Path $mainCheckout '.cargo\config.toml'
    $exportedCargoTargetDir = $false
    $exportedCargoLinker = $false

    if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR) -and -not (Test-Path -LiteralPath $localCargoConfig -PathType Leaf)) {
        if (Test-Path -LiteralPath $mainCargoConfig -PathType Leaf) {
            $cfg = Read-CargoConfigValues -ConfigPath $mainCargoConfig
            if (-not [string]::IsNullOrWhiteSpace($cfg.TargetDir)) {
                $env:CARGO_TARGET_DIR = $cfg.TargetDir
                $exportedCargoTargetDir = $true
            }
            if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER) -and -not [string]::IsNullOrWhiteSpace($cfg.Linker)) {
                $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = $cfg.Linker
                $exportedCargoLinker = $true
            }
        }
    }

    # Linked worktrees must not share the main CARGO_TARGET_DIR: cargo hashes workspace crates by their
    # path relative to the workspace root, so every worktree writes the same build units (e.g.
    # debug\build\gh-core\<hash>) and freshness is judged against whichever tree built last. A run
    # could then test another worktree's code and still pass. Give each linked worktree its own
    # subdirectory of the shared target dir (cold the first time, incremental after); the main
    # checkout keeps using the shared dir. Remove it with -PruneWorktreeTargets once the worktree is gone.
    $worktreeTargetDir = $null
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR) -and -not [string]::IsNullOrWhiteSpace($mainCheckout) -and
        -not [string]::Equals([System.IO.Path]::GetFullPath($mainCheckout).TrimEnd('\'), $fullRepoRoot.TrimEnd('\'), [System.StringComparison]::OrdinalIgnoreCase)) {
        $sharedTarget = [System.IO.Path]::GetFullPath($env:CARGO_TARGET_DIR).TrimEnd('\')
        if ($sharedTarget -notmatch '(?i)[\\/]worktrees[\\/][^\\/]+$') {
            $worktreeTargetDir = Join-Path (Join-Path $sharedTarget 'worktrees') (Get-WorktreeTargetName -RepoRoot $fullRepoRoot)
            $env:CARGO_TARGET_DIR = $worktreeTargetDir
        }
    }

    $ffmpegCmd = Get-Command ffmpeg -ErrorAction SilentlyContinue | Select-Object -First 1
    $ffmpegExe = if ($null -ne $ffmpegCmd) { $ffmpegCmd.Source } else { $null }

    return [PSCustomObject]@{
        RepoRoot               = $fullRepoRoot
        MainCheckout           = $mainCheckout
        WorktreeTargetDir      = $worktreeTargetDir
        CargoTargetDir         = $env:CARGO_TARGET_DIR
        CargoLinker            = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER
        ExportedCargoTargetDir = $exportedCargoTargetDir
        ExportedCargoLinker    = $exportedCargoLinker
        PythonExe              = Resolve-FallbackPath -RepoRoot $fullRepoRoot -MainCheckout $mainCheckout -RelativePath '.venv\Scripts\python.exe' -PathType 'Leaf'
        DataDir                = Resolve-FallbackPath -RepoRoot $fullRepoRoot -MainCheckout $mainCheckout -RelativePath 'data' -PathType 'Container'
        QaSessionsDir          = Resolve-FallbackPath -RepoRoot $fullRepoRoot -MainCheckout $mainCheckout -RelativePath 'scratch\qa_sessions' -PathType 'Container'
        WebScenarioFile        = Resolve-FallbackPath -RepoRoot $fullRepoRoot -MainCheckout $mainCheckout -RelativePath 'scratch\web_scenario_all.json' -PathType 'Leaf'
        FfmpegExe              = $ffmpegExe
    }
}

function Get-MergeBase {
    param(
        [string]$RepoRoot,
        [string]$BaseRef
    )

    $null = & git -C $RepoRoot rev-parse --verify --quiet "$BaseRef^{commit}" 2>$null
    if ($LASTEXITCODE -ne 0) {
        throw "Base ref '$BaseRef' does not resolve to a valid commit."
    }
    $mb = (& git -C $RepoRoot merge-base HEAD $BaseRef 2>&1)
    if ($LASTEXITCODE -ne 0) {
        throw "git merge-base HEAD $BaseRef failed: $($mb -join "`n")"
    }
    $sha = ([string]($mb | Select-Object -First 1)).Trim()
    if ([string]::IsNullOrWhiteSpace($sha)) {
        throw "git merge-base HEAD $BaseRef returned an empty commit SHA."
    }
    return $sha
}

function Get-ChangedFiles {
    param(
        [string]$RepoRoot,
        [string]$MergeBase
    )

    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    $list = New-Object System.Collections.Generic.List[string]

    $commands = @(
        , @('-c', 'core.quotepath=false', 'diff', '--name-only', "$MergeBase...HEAD")
        , @('-c', 'core.quotepath=false', 'diff', '--name-only')
        , @('-c', 'core.quotepath=false', 'diff', '--cached', '--name-only')
        , @('-c', 'core.quotepath=false', 'ls-files', '--others', '--exclude-standard')
    )

    foreach ($gitArgs in $commands) {
        $out = @(& git -C $RepoRoot @gitArgs 2>&1)
        if ($LASTEXITCODE -ne 0) {
            throw "git $($gitArgs -join ' ') failed (exit $LASTEXITCODE): $($out -join "`n")"
        }
        foreach ($line in $out) {
            $norm = Normalize-RepoPath -Path ([string]$line)
            if ($norm.Length -gt 0 -and $seen.Add($norm)) {
                $list.Add($norm)
            }
        }
    }

    return $list.ToArray()
}

function Get-ChangedBaselineFiles {
    param(
        [string]$RepoRoot,
        [string]$MergeBase
    )

    $out = @(& git -C $RepoRoot -c core.quotepath=false diff --name-only $MergeBase -- @($script:ProtectedBaselineFiles) 2>&1)
    if ($LASTEXITCODE -ne 0) {
        throw "git diff for baseline files failed (exit $LASTEXITCODE): $($out -join "`n")"
    }
    $found = @(
        $out |
            ForEach-Object { Normalize-RepoPath -Path ([string]$_) } |
            Where-Object { $_.Length -gt 0 } |
            Select-Object -Unique
    )
    return $found
}

function Format-Duration {
    param([Nullable[double]]$Seconds)

    if ($null -eq $Seconds) {
        return '-'
    }
    return ('{0:F2}s' -f $Seconds)
}

# CPU-heavy checks apply BelowNormal priority strictly to their child processes (their descendants
# inherit it on Windows), keeping the coordinator and parallel browser track at Normal.
$script:LowPriorityChecks = @('clippy', 'nextest', 'frames', 'qa')
$script:BrowserTrackChecks = @('provider-fixtures', 'ext-smoke', 'provider-live', 'web-bench')
$script:RustTrackChecks = @('clippy', 'nextest', 'frames', 'blackbox', 'qa')
$script:BrowserReservedCpus = 4
$script:MinRustCpus = 2

$script:WorkerAutoVars = [System.Collections.Generic.HashSet[string]]::new(
    [string[]]@(
        '_', 'args', 'input', 'this', 'PSBoundParameters', 'MyInvocation', 'PSScriptRoot',
        'PSCommandPath', 'ExecutionContext', 'Host', 'PID', 'PSVersionTable', 'true', 'false',
        'null', 'Error', 'LASTEXITCODE', '?', '^', '$', 'Matches', 'OFS', 'HOME', 'PWD',
        'ShellId', 'PSEdition', 'PSHOME', 'PSCulture', 'PSUICulture', 'FormatEnumerationLimit',
        'MaximumHistoryCount', 'NestedPromptLevel', 'StackTrace', 'ConsoleFileName',
        'ConfirmPreference', 'DebugPreference', 'ErrorActionPreference', 'ErrorView',
        'InformationPreference', 'ProgressPreference', 'VerbosePreference', 'WarningPreference',
        'WhatIfPreference', 'OutputEncoding', 'PSDefaultParameterValues', 'PSEmailServer',
        'PSModuleAutoLoadingPreference', 'PSNativeCommandUseErrorActionPreference', 'PSStyle',
        'EnabledExperimentalFeatures', 'IsCoreCLR', 'IsLinux', 'IsMacOS', 'IsWindows', 'PROFILE',
        'PSItem', 'ForEach', 'Switch', 'PSCmdlet', 'Event', 'EventArgs', 'EventSubscriber', 'Sender'
    ),
    [System.StringComparer]::OrdinalIgnoreCase
)

function Initialize-CheckRuntime {
    if ('GenshinCheck.ProcessRunner' -as [type]) {
        return
    }
    $csharp = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace GenshinCheck {
    public sealed class RebindScriptBlock {
        public object Descriptor;
        public RebindScriptBlock(object descriptor) {
            Descriptor = descriptor;
        }
    }

    public static class JobHelper {
        [StructLayout(LayoutKind.Sequential)]
        private struct JOBOBJECT_BASIC_LIMIT_INFORMATION {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct IO_COUNTERS {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetInformationJobObject(
            IntPtr hJob,
            int infoClass,
            ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION info,
            uint length
        );

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool TerminateJobObject(IntPtr hJob, uint exitCode);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr hObject);

        public static ulong ComputeReservedAffinityMask(ulong parentMask, int reserveCpus, int minCpus) {
            int maxBits = IntPtr.Size * 8;
            if (maxBits > 64) {
                maxBits = 64;
            }
            int avail = 0;
            for (int b = 0; b < maxBits; b++) {
                if (((parentMask >> b) & 1UL) != 0) {
                    avail++;
                }
            }
            if (avail <= minCpus || reserveCpus <= 0) {
                return 0UL;
            }
            int keep = Math.Max(minCpus, avail - reserveCpus);
            if (keep >= avail) {
                return 0UL;
            }
            ulong mask = 0UL;
            int taken = 0;
            for (int b = 0; b < maxBits && taken < keep; b++) {
                if (((parentMask >> b) & 1UL) != 0) {
                    mask |= (1UL << b);
                    taken++;
                }
            }
            return mask;
        }

        public static ulong ComputeReservedAffinityMask(int reserveCpus, int minCpus) {
            ulong parentMask = unchecked((ulong)Process.GetCurrentProcess().ProcessorAffinity.ToInt64());
            return ComputeReservedAffinityMask(parentMask, reserveCpus, minCpus);
        }

        public static IntPtr CreateJob(uint pinnedPriorityClass, ulong affinityMask) {
            IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
            if (job == IntPtr.Zero) {
                return IntPtr.Zero;
            }
            const uint killOnClose = 0x2000u; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            const uint limitPriority = 0x0020u; // JOB_OBJECT_LIMIT_PRIORITY_CLASS
            const uint limitAffinity = 0x0010u; // JOB_OBJECT_LIMIT_AFFINITY
            uint infoSize = (uint)Marshal.SizeOf<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();

            uint prioFlag = (pinnedPriorityClass != 0u) ? limitPriority : 0u;
            uint affFlag = (affinityMask != 0UL) ? limitAffinity : 0u;
            uint[] candidates = new uint[] {
                killOnClose | prioFlag | affFlag,
                killOnClose | affFlag,
                killOnClose | prioFlag,
                killOnClose
            };
            for (int i = 0; i < candidates.Length; i++) {
                uint flags = candidates[i];
                if (i > 0 && flags == candidates[0]) {
                    continue;
                }
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
                info.BasicLimitInformation.LimitFlags = flags;
                if ((flags & limitPriority) != 0u) {
                    info.BasicLimitInformation.PriorityClass = pinnedPriorityClass;
                }
                if ((flags & limitAffinity) != 0u) {
                    info.BasicLimitInformation.Affinity = new UIntPtr(affinityMask);
                }
                if (SetInformationJobObject(job, 9, ref info, infoSize)) {
                    return job;
                }
            }
            CloseHandle(job);
            return IntPtr.Zero;
        }

        public static IntPtr CreateKillOnCloseJob() {
            return CreateJob(0u, 0UL);
        }

        public static void AssignProcess(IntPtr job, Process proc) {
            if (job == IntPtr.Zero || proc == null) {
                return;
            }
            try {
                if (!proc.HasExited) {
                    AssignProcessToJobObject(job, proc.Handle);
                }
            } catch (InvalidOperationException ex) {
                // Safe: process exited before handle lookup during race with short-lived child.
                System.Diagnostics.Debug.WriteLine("AssignProcess skipped (exited): " + ex.Message);
            } catch (System.ComponentModel.Win32Exception ex) {
                // Safe: OS denied or raced on transient handle; explicit Kill(true) covers fallback.
                Console.Error.WriteLine("[runner] WARN: AssignProcessToJobObject failed: " + ex.Message);
            }
        }

        public static void TerminateJob(IntPtr job) {
            if (job != IntPtr.Zero) {
                TerminateJobObject(job, 130);
            }
        }

        public static void CloseJob(IntPtr job) {
            if (job != IntPtr.Zero) {
                CloseHandle(job);
            }
        }
    }

    public sealed class CheckContext {
        public readonly string Name;
        public readonly bool BelowNormal;
        public readonly bool PinNormalPriority;
        public readonly ulong AffinityMask;
        public readonly bool StreamLive;
        private readonly TextWriter _liveOut;
        private readonly StringBuilder _buffer = new StringBuilder();
        private readonly object _bufLock = new object();
        private readonly HashSet<Process> _procs = new HashSet<Process>();
        private readonly HashSet<IntPtr> _jobs = new HashSet<IntPtr>();
        private readonly object _procLock = new object();
        private volatile bool _cancelled;

        public bool IsCancelled {
            get { return _cancelled; }
        }

        public CheckContext(string name, bool belowNormal, bool streamLive, TextWriter liveOut)
            : this(name, belowNormal, false, 0UL, streamLive, liveOut) {
        }

        public CheckContext(string name, bool belowNormal, bool pinNormalPriority, ulong affinityMask, bool streamLive, TextWriter liveOut) {
            Name = name;
            BelowNormal = belowNormal;
            PinNormalPriority = pinNormalPriority;
            AffinityMask = affinityMask;
            StreamLive = streamLive;
            _liveOut = liveOut;
        }

        public void WriteLine(string value) {
            string line = value ?? string.Empty;
            lock (_bufLock) {
                _buffer.AppendLine(line);
            }
            if (StreamLive && _liveOut != null) {
                lock (ConsoleRouter.ConsoleLock) {
                    _liveOut.WriteLine(line);
                }
            }
        }

        public void Write(string value) {
            string text = value ?? string.Empty;
            lock (_bufLock) {
                _buffer.Append(text);
            }
            if (StreamLive && _liveOut != null) {
                lock (ConsoleRouter.ConsoleLock) {
                    _liveOut.Write(text);
                }
            }
        }

        public void Write(char value) {
            lock (_bufLock) {
                _buffer.Append(value);
            }
            if (StreamLive && _liveOut != null) {
                lock (ConsoleRouter.ConsoleLock) {
                    _liveOut.Write(value);
                }
            }
        }

        public string GetBufferedOutput() {
            lock (_bufLock) {
                return _buffer.ToString();
            }
        }

        public bool RegisterProcess(Process proc, IntPtr job) {
            lock (_procLock) {
                if (_cancelled) {
                    return false;
                }
                _procs.Add(proc);
                if (job != IntPtr.Zero) {
                    _jobs.Add(job);
                }
                return true;
            }
        }

        public void UnregisterProcess(Process proc, IntPtr job) {
            lock (_procLock) {
                _procs.Remove(proc);
                if (job != IntPtr.Zero) {
                    _jobs.Remove(job);
                }
            }
        }

        public void CancelAndKillAll() {
            List<Process> procSnapshot;
            List<IntPtr> jobSnapshot;
            lock (_procLock) {
                _cancelled = true;
                procSnapshot = new List<Process>(_procs);
                jobSnapshot = new List<IntPtr>(_jobs);
            }
            foreach (IntPtr job in jobSnapshot) {
                JobHelper.TerminateJob(job);
            }
            foreach (Process p in procSnapshot) {
                try {
                    if (!p.HasExited) {
                        p.Kill(true);
                    }
                } catch (InvalidOperationException ex) {
                    // Safe: process exited between snapshot and Kill(true).
                    System.Diagnostics.Debug.WriteLine("Kill skipped (exited): " + ex.Message);
                } catch (System.ComponentModel.Win32Exception ex) {
                    // Safe: process already terminating or access denied on closing child tree.
                    Console.Error.WriteLine("[runner] WARN: Process.Kill failed: " + ex.Message);
                }
            }
        }
    }

    public sealed class ConsoleRouter : TextWriter {
        public static readonly AsyncLocal<CheckContext> Current = new AsyncLocal<CheckContext>();
        public static readonly object ConsoleLock = new object();
        public readonly TextWriter Original;

        public ConsoleRouter(TextWriter original) {
            Original = original;
        }

        public override Encoding Encoding {
            get { return Original.Encoding; }
        }

        public override void Write(char value) {
            CheckContext ctx = Current.Value;
            if (ctx != null) {
                ctx.Write(value);
            } else {
                lock (ConsoleLock) {
                    Original.Write(value);
                }
            }
        }

        public override void Write(string value) {
            CheckContext ctx = Current.Value;
            if (ctx != null) {
                ctx.Write(value);
            } else {
                lock (ConsoleLock) {
                    Original.Write(value);
                }
            }
        }

        public override void WriteLine() {
            WriteLine(string.Empty);
        }

        public override void WriteLine(string value) {
            CheckContext ctx = Current.Value;
            if (ctx != null) {
                ctx.WriteLine(value);
            } else {
                lock (ConsoleLock) {
                    Original.WriteLine(value);
                }
            }
        }

        public override void Flush() {
            CheckContext ctx = Current.Value;
            if (ctx == null) {
                lock (ConsoleLock) {
                    Original.Flush();
                }
            }
        }

        public void WriteBlockAtomic(string text) {
            lock (ConsoleLock) {
                Original.Write(text);
                Original.Flush();
            }
        }
    }

    public static class ProcessRunner {
        public static int Run(string filePath, string[] arguments, string workingDirectory, CheckContext ctx) {
            if (ctx != null && ctx.IsCancelled) {
                return 130;
            }

            ProcessStartInfo psi = new ProcessStartInfo();
            psi.FileName = filePath;
            psi.UseShellExecute = false;
            psi.CreateNoWindow = true;
            psi.RedirectStandardOutput = true;
            psi.RedirectStandardError = true;
            psi.StandardOutputEncoding = Encoding.UTF8;
            psi.StandardErrorEncoding = Encoding.UTF8;
            if (!string.IsNullOrWhiteSpace(workingDirectory)) {
                psi.WorkingDirectory = workingDirectory;
            }
            if (arguments != null) {
                for (int i = 0; i < arguments.Length; i++) {
                    psi.ArgumentList.Add(arguments[i] ?? string.Empty);
                }
            }

            uint pinnedPriority = 0u;
            ulong affinityMask = 0UL;
            if (ctx != null) {
                affinityMask = ctx.AffinityMask;
                if (ctx.BelowNormal) {
                    pinnedPriority = 0x00004000u; // BELOW_NORMAL_PRIORITY_CLASS
                } else if (ctx.PinNormalPriority && Process.GetCurrentProcess().PriorityClass == ProcessPriorityClass.Normal) {
                    // Prevent Chromium from demoting background tab renderers (e.g. HoYoLAB) to Idle (prio 4) under BelowNormal siblings.
                    pinnedPriority = 0x00000020u; // NORMAL_PRIORITY_CLASS
                }
            }

            IntPtr job = JobHelper.CreateJob(pinnedPriority, affinityMask);
            try {
                using (Process proc = new Process()) {
                    proc.StartInfo = psi;
                    proc.Start();
                    JobHelper.AssignProcess(job, proc);

                    if (ctx != null && ctx.BelowNormal) {
                        try {
                            if (!proc.HasExited) {
                                proc.PriorityClass = ProcessPriorityClass.BelowNormal;
                            }
                        } catch (InvalidOperationException ex) {
                            // Safe: fast child exited before PriorityClass could be lowered.
                            System.Diagnostics.Debug.WriteLine("PriorityClass skipped (exited): " + ex.Message);
                        } catch (System.ComponentModel.Win32Exception ex) {
                            // Safe: OS refused priority adjustment; child executes normally at default priority.
                            Console.Error.WriteLine("[runner] WARN: PriorityClass BelowNormal skipped: " + ex.Message);
                        }
                    }

                    if (ctx != null && !ctx.RegisterProcess(proc, job)) {
                        JobHelper.TerminateJob(job);
                        try {
                            if (!proc.HasExited) {
                                proc.Kill(true);
                            }
                        } catch (InvalidOperationException ex) {
                            // Safe: child already exited when cancel raced before tracking.
                            System.Diagnostics.Debug.WriteLine("Pre-run Kill skipped (exited): " + ex.Message);
                        } catch (System.ComponentModel.Win32Exception ex) {
                            // Safe: child already terminating; WaitForExit below drains or times out.
                            Console.Error.WriteLine("[runner] WARN: pre-run Kill failed: " + ex.Message);
                        }
                        try {
                            proc.WaitForExit(2000);
                        } catch (InvalidOperationException ex) {
                            // Safe: process handle already released during abort.
                            System.Diagnostics.Debug.WriteLine("WaitForExit skipped: " + ex.Message);
                        } catch (System.ComponentModel.Win32Exception ex) {
                            // Safe: WaitForExit failed on aborting child handle.
                            Console.Error.WriteLine("[runner] WARN: WaitForExit failed: " + ex.Message);
                        }
                        return 130;
                    }

                    try {
                        Action<StreamReader> drain = delegate(StreamReader reader) {
                            try {
                                string line;
                                while ((line = reader.ReadLine()) != null) {
                                    if (ctx != null) {
                                        ctx.WriteLine(line);
                                    } else {
                                        Console.Out.WriteLine(line);
                                    }
                                }
                            } catch (System.IO.IOException ex) {
                                // Safe: pipe closed abruptly when cancelled child process tree exited.
                                System.Diagnostics.Debug.WriteLine("Pipe drain closed: " + ex.Message);
                            } catch (ObjectDisposedException ex) {
                                // Safe: stream reader disposed during runner teardown.
                                System.Diagnostics.Debug.WriteLine("Pipe drain disposed: " + ex.Message);
                            }
                        };

                        Task outTask = Task.Run(delegate { drain(proc.StandardOutput); });
                        Task errTask = Task.Run(delegate { drain(proc.StandardError); });

                        proc.WaitForExit();
                        try {
                            Task.WaitAll(new Task[] { outTask, errTask }, (ctx != null && ctx.IsCancelled) ? 1500 : 10000);
                        } catch (AggregateException ex) {
                            // Safe: stream drain tasks aborted when child pipes closed on cancel.
                            Console.Error.WriteLine("[runner] WARN: output drain wait failed: " + ex.Message);
                        } catch (ObjectDisposedException ex) {
                            // Safe: wait handle disposed while completing output drain.
                            System.Diagnostics.Debug.WriteLine("WaitAll disposed: " + ex.Message);
                        }

                        if (ctx != null && ctx.IsCancelled) {
                            return 130;
                        }
                        return proc.ExitCode;
                    } finally {
                        if (ctx != null) {
                            ctx.UnregisterProcess(proc, job);
                        }
                    }
                }
            } finally {
                JobHelper.CloseJob(job);
            }
        }
    }
}
'@
    Add-Type -TypeDefinition $csharp -ErrorAction Stop
}

function Invoke-NativeStream {
    param(
        [string]$FilePath,
        [string[]]$ArgumentList = @()
    )

    Initialize-CheckRuntime
    $resolvedPath = $FilePath
    if (Test-Path -LiteralPath $FilePath -PathType Leaf) {
        $resolvedPath = [System.IO.Path]::GetFullPath($FilePath)
    } else {
        $cmd = Get-Command -Name $FilePath -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -ne $cmd -and -not [string]::IsNullOrWhiteSpace($cmd.Source)) {
            $resolvedPath = $cmd.Source
        }
    }

    $argArray = [string[]]@($ArgumentList)
    if ($resolvedPath -match '\.(?i)(cmd|bat)$') {
        $wrapped = New-Object System.Collections.Generic.List[string]
        $wrapped.Add('/d')
        $wrapped.Add('/c')
        $wrapped.Add($resolvedPath)
        foreach ($a in $argArray) { $wrapped.Add($a) }
        $resolvedPath = 'cmd.exe'
        $argArray = $wrapped.ToArray()
    }

    $workDir = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
    $ctx = [GenshinCheck.ConsoleRouter]::Current.Value
    $rc = [GenshinCheck.ProcessRunner]::Run($resolvedPath, $argArray, $workDir, $ctx)
    $global:LASTEXITCODE = $rc
    return [int]$rc
}

function New-WorkerInitialSessionState {
    $iss = [System.Management.Automation.Runspaces.InitialSessionState]::CreateDefault()
    $helperFuncs = @(
        'Normalize-RepoPath'
        'Evaluate-Guards'
        'Count-RustIgnoreInDir'
        'Count-RustIgnoreAtRef'
        'Get-ChangedBaselineFiles'
        'Initialize-CheckRuntime'
        'Invoke-NativeStream'
        'Enter-QaRunLock'
        'Exit-QaRunLock'
        'Resolve-CargoTargetDirectory'
        'Invoke-LockedBuildAndCopy'
    )
    foreach ($fnName in $helperFuncs) {
        $fnItem = Get-Item -LiteralPath "Function:\$fnName" -ErrorAction Stop
        $iss.Commands.Add([System.Management.Automation.Runspaces.SessionStateFunctionEntry]::new($fnItem.Name, $fnItem.Definition))
    }
    $constVars = @{
        CheckOrder             = $script:CheckOrder
        ProtectedBaselineFiles = $script:ProtectedBaselineFiles
        RustIgnoreAttr         = $script:RustIgnoreAttr
        LowPriorityChecks      = $script:LowPriorityChecks
        QaRunMutexName         = $script:QaRunMutexName
    }
    foreach ($kv in $constVars.GetEnumerator()) {
        $iss.Variables.Add([System.Management.Automation.Runspaces.SessionStateVariableEntry]::new($kv.Key, $kv.Value, ''))
    }
    return $iss
}

function Export-ScriptBlockDescriptor {
    param(
        [scriptblock]$Sb,
        [int]$Depth = 0
    )

    $vars = @{}
    if ($null -ne $Sb.Module -and $Depth -lt 4) {
        $modVars = & $Sb.Module { Get-Variable -Scope Script }
        foreach ($v in $modVars) {
            if ($script:WorkerAutoVars.Contains($v.Name)) { continue }
            if ($v.Name.StartsWith('__gh_', [System.StringComparison]::OrdinalIgnoreCase)) { continue }
            $skipMask = [System.Management.Automation.ScopedItemOptions]::Constant `
                -bor [System.Management.Automation.ScopedItemOptions]::ReadOnly `
                -bor [System.Management.Automation.ScopedItemOptions]::AllScope
            if (($v.Options -band $skipMask) -ne 0) { continue }
            if ($v.Value -is [scriptblock]) {
                $vars[$v.Name] = [GenshinCheck.RebindScriptBlock]::new((Export-ScriptBlockDescriptor -Sb $v.Value -Depth ($Depth + 1)))
            } else {
                $vars[$v.Name] = $v.Value
            }
        }
    }
    return [PSCustomObject]@{
        Code = $Sb.ToString()
        Vars = $vars
    }
}

function Get-CheckSchedule {
    param(
        [object[]]$Plan,
        [switch]$Serial
    )

    $selectedLookup = @{}
    foreach ($item in $Plan) {
        if ($item.Selected) {
            $selectedLookup[[string]$item.Name] = $item
        }
    }

    $stages = New-Object System.Collections.Generic.List[object]
    if ($Serial) {
        foreach ($item in $Plan) {
            if ($item.Selected) {
                $stages.Add([PSCustomObject]@{
                    Tracks = @([PSCustomObject]@{ Items = @($item) })
                })
            }
        }
        return @($stages.ToArray())
    }

    $stageTemplates = @(
        [PSCustomObject]@{
            Tracks = @(
                [PSCustomObject]@{ Names = @('guards') }
                [PSCustomObject]@{ Names = @('audit') }
                [PSCustomObject]@{ Names = @('ext-i18n') }
                [PSCustomObject]@{ Names = @('multimap-unit') }
            )
        }
        [PSCustomObject]@{ Tracks = @([PSCustomObject]@{ Names = @('clippy') }) }
        [PSCustomObject]@{ Tracks = @([PSCustomObject]@{ Names = @('nextest') }) }
        [PSCustomObject]@{
            Tracks = @(
                [PSCustomObject]@{ Names = @('frames', 'blackbox', 'qa') }
                [PSCustomObject]@{ Names = @('provider-fixtures', 'ext-smoke') }
            )
        }
        [PSCustomObject]@{ Tracks = @([PSCustomObject]@{ Names = @('web-bench') }) }
        [PSCustomObject]@{ Tracks = @([PSCustomObject]@{ Names = @('provider-live') }) }
    )

    $placed = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    foreach ($template in $stageTemplates) {
        $activeTracks = New-Object System.Collections.Generic.List[object]
        foreach ($trackDef in $template.Tracks) {
            $trackItems = New-Object System.Collections.Generic.List[object]
            foreach ($name in $trackDef.Names) {
                if ($selectedLookup.ContainsKey($name) -and $placed.Add($name)) {
                    $trackItems.Add($selectedLookup[$name])
                }
            }
            if ($trackItems.Count -gt 0) {
                $activeTracks.Add([PSCustomObject]@{ Items = @($trackItems.ToArray()) })
            }
        }
        if ($activeTracks.Count -gt 0) {
            $stages.Add([PSCustomObject]@{ Tracks = @($activeTracks.ToArray()) })
        }
    }

    foreach ($item in $Plan) {
        $name = [string]$item.Name
        if ($item.Selected -and $placed.Add($name)) {
            $stages.Add([PSCustomObject]@{
                Tracks = @([PSCustomObject]@{ Items = @($item) })
            })
        }
    }

    return @($stages.ToArray())
}

function Parse-QaCacheFromOutput {
    param([string]$Text)

    if ([string]::IsNullOrWhiteSpace($Text)) {
        return [PSCustomObject]@{ Text = $null; Hits = $null; Total = $null }
    }
    $allMatches = [regex]::Matches($Text, '(?i)\bcache:\s*(\d+)\s*/\s*(\d+)\b')
    if ($allMatches.Count -eq 0) {
        return [PSCustomObject]@{ Text = $null; Hits = $null; Total = $null }
    }
    $last = $allMatches[$allMatches.Count - 1]
    $hits = [int]$last.Groups[1].Value
    $total = [int]$last.Groups[2].Value
    return [PSCustomObject]@{
        Text  = "$hits/$total"
        Hits  = $hits
        Total = $total
    }
}

function Get-DefaultHistoryPath {
    $localAppData = $env:LOCALAPPDATA
    if ([string]::IsNullOrWhiteSpace($localAppData)) {
        $localAppData = [Environment]::GetFolderPath('LocalApplicationData')
    }
    return Join-Path (Join-Path $localAppData 'GenshinHelperDev') 'check_history.jsonl'
}

function New-CheckHistoryRecord {
    param(
        [object]$RunResult,
        [string]$Tier,
        [string[]]$ExplicitChecks = @(),
        [switch]$Serial,
        [string]$GitSha = 'unknown',
        [string]$Worktree = 'unknown',
        [string]$Timestamp = ''
    )

    if ([string]::IsNullOrWhiteSpace($Timestamp)) {
        $Timestamp = [DateTimeOffset]::Now.ToString('o')
    }
    $checksMap = [ordered]@{}
    foreach ($r in $RunResult.Rows) {
        $checksMap[[string]$r.Name] = [ordered]@{
            status  = [string]$r.Status
            seconds = $r.DurationSeconds
        }
    }
    return [ordered]@{
        timestamp       = $Timestamp
        git_sha         = $GitSha
        worktree        = $Worktree
        tier            = $Tier
        explicit_checks = @($ExplicitChecks)
        mode            = if ($Serial) { 'serial' } else { 'parallel' }
        serial          = [bool]$Serial
        result          = if ($RunResult.Passed) { 'PASS' } else { 'FAIL' }
        failed_check    = $RunResult.FailedCheck
        exit_code       = [int]$RunResult.ExitCode
        wall_seconds    = [double]$RunResult.WallSeconds
        sum_seconds     = [double]$RunResult.SumOfStepsSeconds
        qa_cache        = $RunResult.QaCacheText
        qa_cache_hits   = $RunResult.QaCacheHits
        qa_cache_total  = $RunResult.QaCacheTotal
        checks          = $checksMap
    }
}

function Write-CheckHistoryEntry {
    param(
        [object]$Record,
        [string]$HistoryPath = (Get-DefaultHistoryPath)
    )

    $dir = Split-Path -Path $HistoryPath -Parent
    if (-not [string]::IsNullOrWhiteSpace($dir) -and -not (Test-Path -LiteralPath $dir -PathType Container)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $line = ($Record | ConvertTo-Json -Depth 6 -Compress) + [Environment]::NewLine
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    $mutex = [System.Threading.Mutex]::new($false, 'Local\GenshinHelperCheckHistoryWrite')
    $acquired = $false
    try {
        try {
            $acquired = $mutex.WaitOne([TimeSpan]::FromSeconds(5))
        } catch [System.Threading.AbandonedMutexException] {
            $acquired = $true
        }
        [System.IO.File]::AppendAllText($HistoryPath, $line, $utf8NoBom)
    } finally {
        if ($acquired) {
            try {
                $mutex.ReleaseMutex()
            } catch [System.ApplicationException], [System.ObjectDisposedException] {
                # Safe: mutex ownership already lost or handle disposed during history teardown.
                [Console]::Error.WriteLine("[history] WARN: mutex release skipped: $($_.Exception.Message)")
            }
        }
        $mutex.Dispose()
    }
}

function Read-CheckHistory {
    param(
        [string]$HistoryPath = (Get-DefaultHistoryPath),
        [int]$Count = 10
    )

    if ($Count -lt 1) { $Count = 10 }
    if (-not (Test-Path -LiteralPath $HistoryPath -PathType Leaf)) {
        return @()
    }
    $lines = [System.IO.File]::ReadAllLines($HistoryPath, [System.Text.Encoding]::UTF8)
    $parsed = New-Object System.Collections.Generic.List[object]
    $malformedCount = 0
    foreach ($raw in $lines) {
        if ([string]::IsNullOrWhiteSpace($raw)) { continue }
        try {
            $obj = $raw | ConvertFrom-Json
            if ($null -ne $obj) {
                $parsed.Add($obj)
            }
        } catch [System.ArgumentException], [System.FormatException], [System.InvalidOperationException] {
            # Safe: ignore corrupt JSONL entry and report skipped count once after parsing.
            $malformedCount++
        }
    }
    if ($malformedCount -gt 0) {
        [Console]::Error.WriteLine("[history] skipped $malformedCount malformed line(s)")
    }
    if ($parsed.Count -le $Count) {
        return @($parsed.ToArray())
    }
    $start = $parsed.Count - $Count
    $slice = New-Object System.Collections.Generic.List[object]
    for ($k = $start; $k -lt $parsed.Count; $k++) {
        $slice.Add($parsed[$k])
    }
    return @($slice.ToArray())
}

function Format-CheckHistoryTable {
    param([object[]]$Records = @())

    $out = New-Object System.Collections.Generic.List[string]
    if ($Records.Count -eq 0) {
        $out.Add('No check history recorded yet.')
        return @($out.ToArray())
    }
    $fmt = '{0,-19}  {1,-8}  {2,-24}  {3,-12}  {4,-18}  {5,8}  {6,8}  {7,8}'
    $out.Add(($fmt -f 'Timestamp', 'SHA', 'Worktree', 'Mode', 'Result', 'Wall', 'Sum', 'QA Cache'))
    $out.Add(($fmt -f '-------------------', '--------', '------------------------', '------------', '------------------', '--------', '--------', '--------'))
    foreach ($rec in $Records) {
        if ($rec.timestamp -is [DateTimeOffset]) {
            $tsStr = $rec.timestamp.ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss')
        } elseif ($rec.timestamp -is [DateTime]) {
            $tsStr = $rec.timestamp.ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss')
        } else {
            $tsStr = [string]$rec.timestamp
            $dto = [DateTimeOffset]::MinValue
            if ([DateTimeOffset]::TryParse($tsStr, [System.Globalization.CultureInfo]::InvariantCulture, [System.Globalization.DateTimeStyles]::RoundtripKind, [ref]$dto)) {
                $tsStr = $dto.ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss')
            } elseif ($tsStr.Length -gt 19) {
                $tsStr = $tsStr.Substring(0, 19)
            }
        }
        $sha = if ([string]::IsNullOrWhiteSpace([string]$rec.git_sha)) { '-' } else { [string]$rec.git_sha }
        if ($sha.Length -gt 8) { $sha = $sha.Substring(0, 8) }
        $wt = if ([string]::IsNullOrWhiteSpace([string]$rec.worktree)) { '-' } else { [string]$rec.worktree }
        if ($wt.Length -gt 24) { $wt = $wt.Substring(0, 22) + '..' }
        $explicitCount = if ($null -ne $rec.explicit_checks) { @($rec.explicit_checks).Count } else { 0 }
        $modeBase = if ($explicitCount -gt 0) { 'explicit' } else { [string]$rec.tier }
        if ([string]::IsNullOrWhiteSpace($modeBase)) { $modeBase = 'auto' }
        $modeTag = if ($rec.serial) { "$modeBase/ser" } else { "$modeBase/par" }
        if ($modeTag.Length -gt 12) { $modeTag = $modeTag.Substring(0, 12) }
        $resStr = if ([string]$rec.result -eq 'PASS') { 'PASS' } elseif (-not [string]::IsNullOrWhiteSpace([string]$rec.failed_check)) { "FAIL($($rec.failed_check))" } else { 'FAIL' }
        if ($resStr.Length -gt 18) { $resStr = $resStr.Substring(0, 16) + '..' }
        $wallStr = Format-Duration -Seconds ([Nullable[double]]$rec.wall_seconds)
        $sumStr = Format-Duration -Seconds ([Nullable[double]]$rec.sum_seconds)
        $cacheStr = if ([string]::IsNullOrWhiteSpace([string]$rec.qa_cache)) { '-' } else { [string]$rec.qa_cache }
        $out.Add(($fmt -f $tsStr, $sha, $wt, $modeTag, $resStr, $wallStr, $sumStr, $cacheStr))
    }
    return @($out.ToArray())
}

function Invoke-CheckRunner {
    param(
        [object[]]$Plan,
        [hashtable]$Executors,
        [string[]]$NoticeLines = @(),
        [switch]$Quiet,
        [string[]]$LowPriorityChecks = @(),
        [switch]$Serial,
        [System.IO.TextWriter]$OutputWriter = $null
    )

    Initialize-CheckRuntime
    $baseWriter = if ($null -ne $OutputWriter) { $OutputWriter } else { [Console]::Out }
    $router = [GenshinCheck.ConsoleRouter]::new($baseWriter)
    $prevOut = [Console]::Out
    [Console]::SetOut($router)

    $orderIndex = @{}
    for ($idx = 0; $idx -lt $Plan.Count; $idx++) {
        $orderIndex[[string]$Plan[$idx].Name] = $idx
    }

    $resultsByName = @{}
    $failedCheck = $null
    $firstFailureCode = 0
    $totalStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    $workDir = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
    $capturedSb = New-Object System.Text.StringBuilder

    $writeVisible = {
        param([string]$Block)
        $null = $capturedSb.Append($Block)
        if (-not $Quiet) {
            $router.WriteBlockAtomic($Block)
        }
    }

    $flushBufferedBlock = {
        param([string]$CheckName, [string]$Reason, [string]$Body)
        $header = [Environment]::NewLine + "===> [$CheckName] ($Reason)" + [Environment]::NewLine
        if ([string]::IsNullOrEmpty($Body)) {
            & $writeVisible $header
        } else {
            $trimmed = $Body.TrimEnd("`r", "`n")
            & $writeVisible ($header + $trimmed + [Environment]::NewLine)
        }
    }

    try {
        $stages = @(Get-CheckSchedule -Plan $Plan -Serial:$Serial)
        foreach ($stage in $stages) {
            if ($null -ne $failedCheck) { break }
            $stageTracks = @($stage.Tracks)

            if ($stageTracks.Count -eq 1) {
                $track = @($stageTracks[0].Items)
                foreach ($item in $track) {
                    if ($null -ne $failedCheck) { break }
                    $name = [string]$item.Name
                    $isLow = ($LowPriorityChecks -contains $name)
                    $pinNormal = ($script:BrowserTrackChecks -contains $name)
                    $streamLive = (-not $Quiet) -and ($null -eq $OutputWriter)
                    $liveTarget = if ($null -ne $OutputWriter) { $OutputWriter } else { $router.Original }
                    $ctx = [GenshinCheck.CheckContext]::new($name, $isLow, $pinNormal, [uint64]0, $streamLive, $liveTarget)

                    $headerBlock = [Environment]::NewLine + "===> [$name] ($($item.Reason))" + [Environment]::NewLine
                    if ($streamLive) {
                        & $writeVisible $headerBlock
                    }

                    $sw = [System.Diagnostics.Stopwatch]::StartNew()
                    $outcome = @{ ExitCode = 0 }
                    [GenshinCheck.ConsoleRouter]::Current.Value = $ctx
                    try {
                        if (-not $Executors.ContainsKey($name)) {
                            throw "No executor registered for check '$name'."
                        }
                        & $Executors[$name] $outcome
                        $exitCode = [int]$outcome.ExitCode
                    } catch {
                        $exitCode = 1
                        $ctx.WriteLine("[$name] ERROR: $($_.Exception.Message)")
                    } finally {
                        [GenshinCheck.ConsoleRouter]::Current.Value = $null
                        $sw.Stop()
                    }

                    $dur = [math]::Round($sw.Elapsed.TotalSeconds, 3)
                    $buf = $ctx.GetBufferedOutput()
                    if ($streamLive) {
                        $null = $capturedSb.Append($buf)
                    } else {
                        & $flushBufferedBlock $name $item.Reason $buf
                    }

                    if ($exitCode -eq 0) {
                        $resultsByName[$name] = @{ Status = 'PASS'; DurationSeconds = $dur; ExitCode = 0; Output = $buf }
                    } else {
                        $failedCheck = $name
                        $firstFailureCode = if ($exitCode -ne 0) { $exitCode } else { 1 }
                        $resultsByName[$name] = @{ Status = 'FAIL'; DurationSeconds = $dur; ExitCode = $firstFailureCode; Output = $buf }
                        break
                    }
                }
                continue
            }

            # Multi-track parallel stage: one isolated Runspace per track; buffer while sibling tracks live.
            $iss = New-WorkerInitialSessionState
            $trackStates = New-Object System.Collections.Generic.List[object]
            $workerScript = {
                param($__gh_desc, $__gh_ctx, $__gh_outcome, $__gh_name, $__gh_workDir, $__gh_doneTicks)
                function __GhImportDescriptor($__gh_d) {
                    $__gh_rebind = {
                        param($__gh_node, $__gh_impFn)
                        foreach ($__gh_cn in @('CheckOrder', 'ProtectedBaselineFiles', 'RustIgnoreAttr', 'LowPriorityChecks', 'QaRunMutexName')) {
                            $__gh_cv = Get-Variable -Name $__gh_cn -Scope Global -ErrorAction SilentlyContinue
                            if ($null -ne $__gh_cv) {
                                Set-Variable -Name $__gh_cn -Value $__gh_cv.Value -Scope Local
                            }
                        }
                        foreach ($__gh_kv in $__gh_node.Vars.GetEnumerator()) {
                            $__gh_val = $__gh_kv.Value
                            if ($__gh_val -is [GenshinCheck.RebindScriptBlock]) {
                                $__gh_val = & $__gh_impFn $__gh_val.Descriptor
                            }
                            Set-Variable -Name $__gh_kv.Key -Value $__gh_val -Scope Local
                        }
                        return [scriptblock]::Create($__gh_node.Code).GetNewClosure()
                    }
                    return (& $__gh_rebind $__gh_d ${function:__GhImportDescriptor})
                }

                Set-StrictMode -Version Latest
                $ErrorActionPreference = 'Stop'
                if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                    $PSNativeCommandUseErrorActionPreference = $false
                }
                Set-Location -LiteralPath $__gh_workDir
                [GenshinCheck.ConsoleRouter]::Current.Value = $__gh_ctx
                try {
                    $__gh_sb = __GhImportDescriptor $__gh_desc
                    & $__gh_sb $__gh_outcome
                } catch {
                    if ($null -ne $__gh_ctx -and $__gh_ctx.IsCancelled) {
                        $__gh_outcome.ExitCode = 130
                    } else {
                        $__gh_outcome.ExitCode = 1
                        [Console]::Out.WriteLine("[$__gh_name] ERROR: $($_.Exception.Message)")
                    }
                } finally {
                    [GenshinCheck.ConsoleRouter]::Current.Value = $null
                    $__gh_doneTicks[0] = [System.Diagnostics.Stopwatch]::GetTimestamp()
                }
            }

            try {
                foreach ($trackObj in $stageTracks) {
                    $rs = [runspacefactory]::CreateRunspace($iss)
                    $rs.Open()
                    $trackStates.Add([PSCustomObject]@{
                        Items     = @($trackObj.Items)
                        NextIndex = 0
                        Runspace  = $rs
                        ActiveJob = $null
                        Done      = $false
                    })
                }

                $startNextOnTrack = {
                    param($TrackState)
                    while ($TrackState.NextIndex -lt $TrackState.Items.Count) {
                        $item = $TrackState.Items[$TrackState.NextIndex]
                        $name = [string]$item.Name
                        if (-not $Executors.ContainsKey($name)) {
                            $resultsByName[$name] = @{ Status = 'FAIL'; DurationSeconds = 0.0; ExitCode = 1; Output = "No executor registered for check '$name'." }
                            & $flushBufferedBlock $name $item.Reason "[$name] ERROR: No executor registered for check '$name'."
                            $script:__gh_stageImmediateFail = @{ Name = $name; Code = 1 }
                            $TrackState.Done = $true
                            return
                        }
                        $otherAlive = $false
                        foreach ($other in $trackStates) {
                            if (-not [object]::ReferenceEquals($other, $TrackState) -and -not $other.Done) {
                                $otherAlive = $true
                                break
                            }
                        }
                        $isLow = ($LowPriorityChecks -contains $name)
                        $pinNormal = ($script:BrowserTrackChecks -contains $name)
                        $browserTrackActive = $false
                        foreach ($other in $trackStates) {
                            if (-not [object]::ReferenceEquals($other, $TrackState) -and -not $other.Done) {
                                $scanFrom = if ($null -ne $other.ActiveJob) { [math]::Max(0, $other.NextIndex - 1) } else { $other.NextIndex }
                                for ($si = $scanFrom; $si -lt $other.Items.Count; $si++) {
                                    if ($script:BrowserTrackChecks -contains [string]$other.Items[$si].Name) {
                                        $browserTrackActive = $true
                                        break
                                    }
                                }
                                if ($browserTrackActive) { break }
                            }
                        }
                        $affinityMask = [uint64]0
                        if ($browserTrackActive -and ($script:RustTrackChecks -contains $name)) {
                            $affinityMask = [GenshinCheck.JobHelper]::ComputeReservedAffinityMask($script:BrowserReservedCpus, $script:MinRustCpus)
                        }
                        $streamLive = (-not $Quiet) -and (-not $otherAlive) -and ($null -eq $OutputWriter)
                        $liveTarget = if ($null -ne $OutputWriter) { $OutputWriter } else { $router.Original }
                        $ctx = [GenshinCheck.CheckContext]::new($name, $isLow, $pinNormal, $affinityMask, $streamLive, $liveTarget)
                        if ($streamLive) {
                            & $writeVisible ([Environment]::NewLine + "===> [$name] ($($item.Reason))" + [Environment]::NewLine)
                        }

                        $desc = Export-ScriptBlockDescriptor -Sb $Executors[$name]
                        $outcome = @{ ExitCode = 0 }
                        $doneTicks = [long[]]@(0)
                        $ps = [powershell]::Create()
                        $ps.Runspace = $TrackState.Runspace
                        $null = $ps.AddScript($workerScript).AddArgument($desc).AddArgument($ctx).AddArgument($outcome).AddArgument($name).AddArgument($workDir).AddArgument($doneTicks)
                        $sw = [System.Diagnostics.Stopwatch]::StartNew()
                        $ar = $ps.BeginInvoke()
                        $TrackState.ActiveJob = [PSCustomObject]@{
                            Track       = $TrackState
                            Item        = $item
                            Name        = $name
                            Reason      = [string]$item.Reason
                            PowerShell  = $ps
                            AsyncResult = $ar
                            Context     = $ctx
                            Outcome     = $outcome
                            DoneTicks   = $doneTicks
                            Stopwatch   = $sw
                            Cancelled   = $false
                            StreamLive  = $streamLive
                        }
                        return
                    }
                    $TrackState.Done = $true
                }

                $script:__gh_stageImmediateFail = $null
                foreach ($ts in $trackStates) {
                    & $startNextOnTrack $ts
                    if ($null -ne $script:__gh_stageImmediateFail) {
                        $failedCheck = $script:__gh_stageImmediateFail.Name
                        $firstFailureCode = $script:__gh_stageImmediateFail.Code
                        break
                    }
                }

                while ($null -eq $failedCheck) {
                    $activeJobs = @($trackStates | Where-Object { $null -ne $_.ActiveJob } | ForEach-Object { $_.ActiveJob })
                    if ($activeJobs.Count -eq 0) {
                        break
                    }
                    $waitHandles = [System.Threading.WaitHandle[]]@($activeJobs | ForEach-Object { $_.AsyncResult.AsyncWaitHandle })
                    $null = [System.Threading.WaitHandle]::WaitAny($waitHandles, 50)

                    $completedJobs = @(
                        $activeJobs |
                            Where-Object { $_.AsyncResult.IsCompleted } |
                            Sort-Object -Property @{ Expression = { $t = $_.DoneTicks[0]; if ($t -gt 0) { $t } else { [long]::MaxValue } } }, @{ Expression = { $orderIndex[$_.Name] } }
                    )
                    if ($completedJobs.Count -eq 0) {
                        continue
                    }

                    $tracksToAdvance = New-Object System.Collections.Generic.List[object]
                    foreach ($job in $completedJobs) {
                        $job.Stopwatch.Stop()
                        $dur = [math]::Round($job.Stopwatch.Elapsed.TotalSeconds, 3)
                        $invokeErr = $null
                        try {
                            $null = $job.PowerShell.EndInvoke($job.AsyncResult)
                        } catch {
                            $invokeErr = $_.Exception.Message
                        }
                        if ($job.PowerShell.Streams.Error.Count -gt 0 -and [string]::IsNullOrWhiteSpace($invokeErr)) {
                            $invokeErr = [string]$job.PowerShell.Streams.Error[0]
                        }
                        $job.PowerShell.Dispose()
                        $job.Track.ActiveJob = $null

                        $exitCode = [int]$job.Outcome.ExitCode
                        if ($null -ne $invokeErr -and $exitCode -eq 0) {
                            $exitCode = 1
                            $job.Context.WriteLine("[$($job.Name)] ERROR: $invokeErr")
                        }
                        $buf = $job.Context.GetBufferedOutput()
                        if ($job.StreamLive) {
                            $null = $capturedSb.Append($buf)
                        } else {
                            & $flushBufferedBlock $job.Name $job.Reason $buf
                        }

                        if ($exitCode -eq 0) {
                            $resultsByName[$job.Name] = @{ Status = 'PASS'; DurationSeconds = $dur; ExitCode = 0; Output = $buf }
                            $tracksToAdvance.Add($job.Track)
                        } else {
                            $code = if ($exitCode -ne 0) { $exitCode } else { 1 }
                            $resultsByName[$job.Name] = @{ Status = 'FAIL'; DurationSeconds = $dur; ExitCode = $code; Output = $buf }
                            if ($null -eq $failedCheck) {
                                $failedCheck = $job.Name
                                $firstFailureCode = $code
                                foreach ($otherTrack in $trackStates) {
                                    $otherJob = $otherTrack.ActiveJob
                                    if ($null -ne $otherJob) {
                                        $otherJob.Cancelled = $true
                                        $otherJob.Context.CancelAndKillAll()
                                        try {
                                            $null = $otherJob.PowerShell.BeginStop($null, $null)
                                        } catch [System.InvalidOperationException], [System.ObjectDisposedException] {
                                            # Safe: sibling pipeline already stopping or disposed during fail-fast cancel.
                                            [System.Diagnostics.Debug]::WriteLine("BeginStop skipped for $($otherJob.Name): $($_.Exception.Message)")
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if ($null -ne $failedCheck) {
                        foreach ($otherTrack in $trackStates) {
                            $otherJob = $otherTrack.ActiveJob
                            if ($null -ne $otherJob) {
                                try {
                                    $null = $otherJob.AsyncResult.AsyncWaitHandle.WaitOne(10000)
                                } catch [System.ObjectDisposedException] {
                                    # Safe: wait handle already disposed because sibling finished before wait.
                                    [System.Diagnostics.Debug]::WriteLine("WaitOne skipped for $($otherJob.Name): $($_.Exception.Message)")
                                }
                                $otherJob.Stopwatch.Stop()
                                $cDur = [math]::Round($otherJob.Stopwatch.Elapsed.TotalSeconds, 3)
                                try {
                                    $null = $otherJob.PowerShell.EndInvoke($otherJob.AsyncResult)
                                } catch [System.Management.Automation.PipelineStoppedException] {
                                    # Safe: expected stop exception raised when sibling pipeline is aborted.
                                    [System.Diagnostics.Debug]::WriteLine("Cancelled pipeline $($otherJob.Name) stopped cleanly.")
                                } catch [System.InvalidOperationException], [System.ObjectDisposedException] {
                                    # Safe: pipeline already stopped or disposed before EndInvoke.
                                    [System.Diagnostics.Debug]::WriteLine("EndInvoke skipped for $($otherJob.Name): $($_.Exception.Message)")
                                } catch [System.Management.Automation.RuntimeException], [System.AggregateException] {
                                    # Safe: sibling task unwound with runtime error while being cancelled.
                                    [Console]::Error.WriteLine("[runner] WARN: cancelled $($otherJob.Name) unwound with error: $($_.Exception.Message)")
                                }
                                $otherJob.PowerShell.Dispose()
                                $otherTrack.ActiveJob = $null
                                $cBuf = $otherJob.Context.GetBufferedOutput()
                                $resultsByName[$otherJob.Name] = @{ Status = 'CANCELLED'; DurationSeconds = $cDur; ExitCode = $null; Output = $cBuf }
                                if ($otherJob.StreamLive) {
                                    $null = $capturedSb.Append($cBuf)
                                } else {
                                    $cancelNote = if ([string]::IsNullOrWhiteSpace($cBuf)) { "[$($otherJob.Name)] CANCELLED after $failedCheck failed." } else { $cBuf + [Environment]::NewLine + "[$($otherJob.Name)] CANCELLED after $failedCheck failed." }
                                    & $flushBufferedBlock $otherJob.Name "$($otherJob.Reason); cancelled" $cancelNote
                                }
                            }
                        }
                        break
                    }

                    foreach ($t in $tracksToAdvance) {
                        $t.NextIndex++
                        & $startNextOnTrack $t
                        if ($null -ne $script:__gh_stageImmediateFail) {
                            $failedCheck = $script:__gh_stageImmediateFail.Name
                            $firstFailureCode = $script:__gh_stageImmediateFail.Code
                            break
                        }
                    }
                }
            } finally {
                foreach ($ts in $trackStates) {
                    if ($null -ne $ts.ActiveJob) {
                        try {
                            $ts.ActiveJob.Context.CancelAndKillAll()
                        } catch [System.ObjectDisposedException], [System.InvalidOperationException] {
                            # Safe: active job context already torn down before finally cleanup.
                            [System.Diagnostics.Debug]::WriteLine("CancelAndKillAll skipped: $($_.Exception.Message)")
                        }
                        try {
                            $null = $ts.ActiveJob.PowerShell.BeginStop($null, $null)
                        } catch [System.InvalidOperationException], [System.ObjectDisposedException] {
                            # Safe: pipeline already stopped or disposed before finally cleanup.
                            [System.Diagnostics.Debug]::WriteLine("BeginStop skipped: $($_.Exception.Message)")
                        }
                        try {
                            $null = $ts.ActiveJob.AsyncResult.AsyncWaitHandle.WaitOne(3000)
                        } catch [System.ObjectDisposedException] {
                            # Safe: wait handle closed because pipeline completed before finally wait.
                            [System.Diagnostics.Debug]::WriteLine("WaitOne skipped: $($_.Exception.Message)")
                        }
                        try {
                            $ts.ActiveJob.PowerShell.Dispose()
                        } catch [System.ObjectDisposedException], [System.InvalidOperationException] {
                            # Safe: pipeline already disposed during prior track unwind.
                            [System.Diagnostics.Debug]::WriteLine("PowerShell.Dispose skipped: $($_.Exception.Message)")
                        }
                        $ts.ActiveJob = $null
                    }
                    if ($null -ne $ts.Runspace) {
                        try {
                            $ts.Runspace.Dispose()
                        } catch [System.ObjectDisposedException], [System.InvalidOperationException], [System.Management.Automation.Runspaces.InvalidRunspaceStateException] {
                            # Safe: worker runspace already closed or disposed.
                            [System.Diagnostics.Debug]::WriteLine("Runspace.Dispose skipped: $($_.Exception.Message)")
                        }
                    }
                }
            }
        }
    } finally {
        [GenshinCheck.ConsoleRouter]::Current.Value = $null
        [Console]::SetOut($prevOut)
    }

    $totalStopwatch.Stop()
    $wallSeconds = [math]::Round($totalStopwatch.Elapsed.TotalSeconds, 3)

    $rows = New-Object System.Collections.Generic.List[object]
    foreach ($item in $Plan) {
        $name = [string]$item.Name
        if (-not $item.Selected) {
            $rows.Add([PSCustomObject]@{
                Name            = $name
                Status          = 'NOT SELECTED'
                DurationSeconds = $null
                ExitCode        = $null
            })
        } elseif ($resultsByName.ContainsKey($name)) {
            $res = $resultsByName[$name]
            $rows.Add([PSCustomObject]@{
                Name            = $name
                Status          = $res.Status
                DurationSeconds = $res.DurationSeconds
                ExitCode        = $res.ExitCode
            })
        } else {
            $rows.Add([PSCustomObject]@{
                Name            = $name
                Status          = 'NOT RUN'
                DurationSeconds = $null
                ExitCode        = $null
            })
        }
    }

    $ranRows = @($rows | Where-Object { $null -ne $_.DurationSeconds })
    $sumSecondsRaw = 0.0
    foreach ($rr in $ranRows) {
        $sumSecondsRaw += [double]$rr.DurationSeconds
    }
    $sumOfStepsSeconds = [math]::Round($sumSecondsRaw, 3)

    $slowest = if ($ranRows.Count -gt 0) {
        $ranRows | Sort-Object -Property DurationSeconds -Descending | Select-Object -First 1
    } else {
        $null
    }

    $qaCache = if ($resultsByName.ContainsKey('qa')) {
        Parse-QaCacheFromOutput -Text ([string]$resultsByName['qa'].Output)
    } else {
        [PSCustomObject]@{ Text = $null; Hits = $null; Total = $null }
    }

    $resultLine = if ($null -eq $failedCheck) { 'RESULT: PASS' } else { "RESULT: FAIL ($failedCheck)" }

    $summaryLines = New-Object System.Collections.Generic.List[string]
    $summaryLines.Add('')
    $summaryLines.Add('=== Check Summary ===')
    $summaryLines.Add(('{0,-17}  {1,-12}  {2,10}' -f 'Check', 'Status', 'Duration'))
    $summaryLines.Add(('{0,-17}  {1,-12}  {2,10}' -f '-----------------', '------------', '----------'))
    foreach ($r in $rows) {
        $durStr = Format-Duration -Seconds $r.DurationSeconds
        $summaryLines.Add(('{0,-17}  {1,-12}  {2,10}' -f $r.Name, $r.Status, $durStr))
    }
    $summaryLines.Add("Wall time: $(Format-Duration -Seconds $wallSeconds)  |  Sum of steps: $(Format-Duration -Seconds $sumOfStepsSeconds)")
    if ($null -ne $slowest) {
        $summaryLines.Add("Slowest step: $($slowest.Name) ($(Format-Duration -Seconds $slowest.DurationSeconds))")
    } else {
        $summaryLines.Add('Slowest step: none')
    }
    foreach ($notice in $NoticeLines) {
        if (-not [string]::IsNullOrWhiteSpace($notice)) {
            $summaryLines.Add($notice)
        }
    }
    $summaryLines.Add($resultLine)

    if (-not $Quiet) {
        $summaryBlock = ($summaryLines -join [Environment]::NewLine) + [Environment]::NewLine
        $null = $capturedSb.Append($summaryBlock)
        $baseWriter.Write($summaryBlock)
        $baseWriter.Flush()
    }

    return [PSCustomObject]@{
        Passed            = ($null -eq $failedCheck)
        FailedCheck       = $failedCheck
        ExitCode          = if ($null -eq $failedCheck) { 0 } else { $firstFailureCode }
        ResultLine        = $resultLine
        Rows              = @($rows.ToArray())
        TotalSeconds      = $wallSeconds
        WallSeconds       = $wallSeconds
        SumOfStepsSeconds = $sumOfStepsSeconds
        SlowestName       = if ($null -ne $slowest) { $slowest.Name } else { $null }
        SlowestSeconds    = if ($null -ne $slowest) { $slowest.DurationSeconds } else { $null }
        QaCacheText       = $qaCache.Text
        QaCacheHits       = $qaCache.Hits
        QaCacheTotal      = $qaCache.Total
        SummaryLines      = @($summaryLines.ToArray())
        CapturedOutput    = $capturedSb.ToString()
    }
}

# One heavy `gh-sim qa` replay at a time across every worktree and agent of this user session
# (each run already uses all cores). Only qa runs queue; other checks and other work do not.
$script:QaRunMutexName = 'Local\GenshinHelperCheckQaRun'

function Enter-QaRunLock {
    param(
        [string]$Label = 'qa',
        [TimeSpan]$Timeout = [TimeSpan]::FromMinutes(60),
        [string]$MutexName = $script:QaRunMutexName
    )
    $mutex = [System.Threading.Mutex]::new($false, $MutexName)
    $acquired = $false
    try {
        $acquired = $mutex.WaitOne(0)
        if (-not $acquired) {
            [Console]::Out.WriteLine("[$Label] Another qa replay is running on this machine; waiting for it to finish ...")
            $acquired = $mutex.WaitOne($Timeout)
        }
    } catch [System.Threading.AbandonedMutexException] {
        $acquired = $true
    }
    if (-not $acquired) {
        $mutex.Dispose()
        return $null
    }
    return $mutex
}

function Exit-QaRunLock {
    param($Mutex)
    if ($null -ne $Mutex) {
        try { $Mutex.ReleaseMutex() } catch {}
        $Mutex.Dispose()
    }
}

function Resolve-CargoTargetDirectory {
    param([string]$RepoRoot)

    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        return [System.IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
    }
    $manifestPath = Join-Path $RepoRoot 'rust\Cargo.toml'
    $jsonText = (& cargo metadata --manifest-path $manifestPath --no-deps --format-version 1) -join "`n"
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed (exit $LASTEXITCODE)."
    }
    $meta = $jsonText | ConvertFrom-Json
    if ([string]::IsNullOrWhiteSpace($meta.target_directory)) {
        throw 'cargo metadata did not report target_directory.'
    }
    return [System.IO.Path]::GetFullPath($meta.target_directory)
}

# Parallel agents run check.ps1 from several worktrees that share one CARGO_TARGET_DIR, and cargo
# copies each tree's binaries to the same final path (cv-bench\gh-sim.exe, debug\GenshinHelper.exe).
# Building and then running that shared file lets run A execute the binary run B built a moment
# later (testing B's code), and on Windows a running exe cannot be replaced, so B's build fails with
# "Access is denied". So: build and copy the binaries under one cross-process lock per target dir,
# then run the private copy. The lock is a named mutex, so waiting is event-driven.
function Invoke-LockedBuildAndCopy {
    param(
        [string]$RepoRoot,
        [string[]]$BuildArgs,
        [string[]]$RelativeExes,
        [string]$Label
    )

    $targetDir = Resolve-CargoTargetDirectory -RepoRoot $RepoRoot
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($targetDir.ToLowerInvariant()))).Replace('-', '').Substring(0, 16)
    } finally {
        $sha.Dispose()
    }
    $mutex = [System.Threading.Mutex]::new($false, "Local\GenshinHelperCheckBuild-$hash")
    $acquired = $false
    $lockSw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        try {
            $acquired = $mutex.WaitOne(0)
            if (-not $acquired) {
                [Console]::Out.WriteLine("[$Label] Waiting for another check run to finish building in $targetDir ...")
                $acquired = $mutex.WaitOne([TimeSpan]::FromMinutes(30))
            }
        } catch [System.Threading.AbandonedMutexException] {
            $acquired = $true
        }
        $lockSw.Stop()
        $buildLockWaitSeconds = [math]::Round($lockSw.Elapsed.TotalSeconds, 3)
        if (-not $acquired) {
            [Console]::Out.WriteLine("[$Label] FAIL: build lock for $targetDir still held after 30 min.")
            return @{ ExitCode = 1; BuildLockWaitSeconds = $buildLockWaitSeconds; BuildSeconds = 0.0; CopySeconds = 0.0 }
        }

        $buildSw = [System.Diagnostics.Stopwatch]::StartNew()
        $rc = Invoke-NativeStream -FilePath 'cargo' -ArgumentList $BuildArgs
        $buildSw.Stop()
        $buildSeconds = [math]::Round($buildSw.Elapsed.TotalSeconds, 3)
        if ($rc -ne 0) {
            return @{ ExitCode = $rc; BuildLockWaitSeconds = $buildLockWaitSeconds; BuildSeconds = $buildSeconds; CopySeconds = 0.0 }
        }
        $copySw = [System.Diagnostics.Stopwatch]::StartNew()
        $copyDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-check-bin-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
        New-Item -ItemType Directory -Path $copyDir | Out-Null
        $exes = New-Object System.Collections.Generic.List[string]
        foreach ($rel in $RelativeExes) {
            $src = Join-Path $targetDir $rel
            if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
                [Console]::Out.WriteLine("[$Label] FAIL: built exe not found at $src")
                Remove-Item -LiteralPath $copyDir -Recurse -Force -ErrorAction SilentlyContinue
                $copySw.Stop()
                return @{ ExitCode = 1; BuildLockWaitSeconds = $buildLockWaitSeconds; BuildSeconds = $buildSeconds; CopySeconds = [math]::Round($copySw.Elapsed.TotalSeconds, 3) }
            }
            $dst = Join-Path $copyDir (Split-Path -Path $rel -Leaf)
            Copy-Item -LiteralPath $src -Destination $dst
            $exes.Add($dst)
        }
        $copySw.Stop()
        return @{
            ExitCode             = 0
            CopyDir              = $copyDir
            Exes                 = $exes.ToArray()
            BuildLockWaitSeconds = $buildLockWaitSeconds
            BuildSeconds         = $buildSeconds
            CopySeconds          = [math]::Round($copySw.Elapsed.TotalSeconds, 3)
        }
    } finally {
        if ($acquired) {
            $mutex.ReleaseMutex()
        }
        $mutex.Dispose()
    }
}

function Build-RealExecutors {
    param(
        [object]$EnvInfo,
        [string]$MergeBase,
        [string[]]$QaOnly = @(),
        [int]$QaJobs = 0,
        [switch]$QaNoCache,
        [switch]$AllowBaselineChange,
        [hashtable]$SimState = $null
    )

    $repoRoot = $EnvInfo.RepoRoot
    $manifestPath = Join-Path $repoRoot 'rust\Cargo.toml'
    $stateRef = if ($null -ne $SimState) { $SimState } else { @{ Build = $null } }
    $getSharedSimExe = {
        param([string]$Label)
        if ($null -ne $stateRef.Build) {
            return $stateRef.Build
        }
        $built = Invoke-LockedBuildAndCopy -RepoRoot $repoRoot -Label $Label -RelativeExes @('cv-bench\gh-sim.exe') `
            -BuildArgs @('build', '-q', '--manifest-path', $manifestPath, '--profile', 'cv-bench', '-p', 'gh-sim')
        if ($built.ExitCode -eq 0) {
            $stateRef.Build = $built
        }
        return $built
    }.GetNewClosure()

    return @{
        'guards' = {
            param($outcome)
            $rustTargetExists = Test-Path -LiteralPath (Join-Path $repoRoot 'rust\target')
            $baseIgnoreCount = Count-RustIgnoreAtRef -RepoRoot $repoRoot -Ref $MergeBase
            $currentIgnoreCount = Count-RustIgnoreInDir -RustDir (Join-Path $repoRoot 'rust')
            $changedBaselines = @(Get-ChangedBaselineFiles -RepoRoot $repoRoot -MergeBase $MergeBase)

            $res = Evaluate-Guards `
                -RustTargetExists $rustTargetExists `
                -BaseIgnoreCount $baseIgnoreCount `
                -CurrentIgnoreCount $currentIgnoreCount `
                -ChangedBaselineFiles $changedBaselines `
                -AllowBaselineChange:$AllowBaselineChange

            foreach ($note in $res.Notes) {
                [Console]::Out.WriteLine("[guards] $note")
            }
            foreach ($err in $res.Errors) {
                [Console]::Out.WriteLine("[guards] FAIL: $err")
            }

            # App locale keys & version sync: each locale key must be wired, and every version
            # reference across manifests, Rust, JS, HTML, Inno, and READMEs must match cleanly.
            $localeExit = 1
            $versionExit = 1
            if ([string]::IsNullOrWhiteSpace($EnvInfo.PythonExe)) {
                [Console]::Out.WriteLine('[guards] FAIL: .venv\Scripts\python.exe not found; cannot check app locale keys or version sync.')
            } else {
                $localeExit = Invoke-NativeStream -FilePath $EnvInfo.PythonExe -ArgumentList @('-I', (Join-Path $repoRoot 'scripts\check_locale_keys.py'), '--repo', $repoRoot)
                $versionExit = Invoke-NativeStream -FilePath $EnvInfo.PythonExe -ArgumentList @('-I', (Join-Path $repoRoot 'scripts\bump_version.py'), '--check', '--repo', $repoRoot)
            }
            $outcome.ExitCode = if ($res.Passed -and $localeExit -eq 0 -and $versionExit -eq 0) { 0 } else { 1 }
        }.GetNewClosure()

        'audit' = {
            param($outcome)
            if ([string]::IsNullOrWhiteSpace($EnvInfo.PythonExe)) {
                [Console]::Out.WriteLine('[audit] FAIL: .venv\Scripts\python.exe not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath $EnvInfo.PythonExe -ArgumentList @((Join-Path $repoRoot 'scripts\audit_release.py'), '--strict-ip')
        }.GetNewClosure()

        'ext-i18n' = {
            param($outcome)
            if ([string]::IsNullOrWhiteSpace($EnvInfo.PythonExe)) {
                [Console]::Out.WriteLine('[ext-i18n] FAIL: .venv\Scripts\python.exe not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath $EnvInfo.PythonExe -ArgumentList @((Join-Path $repoRoot 'tests\verify_i18n_and_ext_v5.py'))
        }.GetNewClosure()

        'multimap-unit' = {
            param($outcome)
            if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[multimap-unit] FAIL: node not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'node' -ArgumentList @((Join-Path $repoRoot 'tests\multimap_unit.mjs'))
        }.GetNewClosure()

        'clippy' = {
            param($outcome)
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[clippy] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'cargo' -ArgumentList @('clippy', '--manifest-path', $manifestPath, '--workspace', '--all-targets', '--', '-D', 'warnings')
        }.GetNewClosure()

        'nextest' = {
            param($outcome)
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[nextest] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'cargo' -ArgumentList @('nextest', 'run', '--manifest-path', $manifestPath, '--workspace')
        }.GetNewClosure()

        'frames' = {
            param($outcome)
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[frames] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $bin = & $getSharedSimExe 'frames'
            if ($bin.ExitCode -ne 0) {
                $outcome.ExitCode = $bin.ExitCode
                return
            }
            $framesArgs = New-Object System.Collections.Generic.List[string]
            $framesArgs.Add('frames')
            if (-not [string]::IsNullOrWhiteSpace($EnvInfo.DataDir)) {
                $framesArgs.Add('--data-dir')
                $framesArgs.Add($EnvInfo.DataDir)
            }
            if (-not [string]::IsNullOrWhiteSpace($EnvInfo.QaSessionsDir)) {
                $framesArgs.Add('--sessions')
                $framesArgs.Add($EnvInfo.QaSessionsDir)
            }
            if (-not [string]::IsNullOrWhiteSpace($EnvInfo.FfmpegExe)) {
                $framesArgs.Add('--ffmpeg')
                $framesArgs.Add($EnvInfo.FfmpegExe)
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath $bin.Exes[0] -ArgumentList @($framesArgs.ToArray())
        }.GetNewClosure()

        'provider-fixtures' = {
            param($outcome)
            if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[provider-fixtures] FAIL: node not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'node' -ArgumentList @((Join-Path $repoRoot 'tests\provider_dom_fixtures.mjs'))
        }.GetNewClosure()

        'ext-smoke' = {
            param($outcome)
            if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[ext-smoke] FAIL: node not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $domRc = Invoke-NativeStream -FilePath 'node' -ArgumentList @((Join-Path $repoRoot 'tests\extension_dom_fixtures.mjs'))
            if ($domRc -ne 0) {
                $outcome.ExitCode = $domRc
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'node' -ArgumentList @((Join-Path $repoRoot 'tests\extension_browser_smoke.mjs'))
        }.GetNewClosure()

        'blackbox' = {
            param($outcome)
            if ([string]::IsNullOrWhiteSpace($EnvInfo.PythonExe)) {
                [Console]::Out.WriteLine('[blackbox] FAIL: .venv\Scripts\python.exe not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[blackbox] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            [Console]::Out.WriteLine('[blackbox] Building GenshinHelper.exe and GenshinHelperHost.exe from current tree...')
            $targetDir = Resolve-CargoTargetDirectory -RepoRoot $repoRoot
            if ($targetDir -match '(?i)[\\/]dist([\\/]|$)') {
                [Console]::Out.WriteLine("[blackbox] FAIL: Refusing to test binaries from a target dir under dist/: $targetDir")
                $outcome.ExitCode = 1
                return
            }
            $bin = Invoke-LockedBuildAndCopy -RepoRoot $repoRoot -Label 'blackbox' `
                -RelativeExes @('debug\GenshinHelper.exe', 'debug\GenshinHelperHost.exe') `
                -BuildArgs @('build', '--manifest-path', $manifestPath, '-p', 'gh-app', '-p', 'gh-host', '--bins')
            if ($bin.ExitCode -ne 0) {
                $outcome.ExitCode = $bin.ExitCode
                return
            }
            $serverExe = $bin.Exes[0]
            $hostExe = $bin.Exes[1]
            try {
                [Console]::Out.WriteLine("[blackbox] Testing private copies built from this tree: server=$serverExe host=$hostExe")
                $outcome.ExitCode = Invoke-NativeStream -FilePath $EnvInfo.PythonExe -ArgumentList @((Join-Path $repoRoot 'tests\test_blackbox_contracts.py'), '--server-exe', $serverExe, '--host-exe', $hostExe)
            } finally {
                Remove-Item -LiteralPath $bin.CopyDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }.GetNewClosure()

        'qa' = {
            param($outcome)
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[qa] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            if ([string]::IsNullOrWhiteSpace($EnvInfo.QaSessionsDir)) {
                [Console]::Out.WriteLine('[qa] FAIL: scratch\qa_sessions directory not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            if ([string]::IsNullOrWhiteSpace($EnvInfo.DataDir)) {
                [Console]::Out.WriteLine('[qa] FAIL: data directory not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            if ([string]::IsNullOrWhiteSpace($EnvInfo.FfmpegExe)) {
                [Console]::Out.WriteLine('[qa] FAIL: ffmpeg not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $qaArgs = New-Object System.Collections.Generic.List[string]
            foreach ($a in @('qa', '--sessions', $EnvInfo.QaSessionsDir, '--data-dir', $EnvInfo.DataDir, '--ffmpeg', $EnvInfo.FfmpegExe)) {
                $qaArgs.Add($a)
            }
            foreach ($sess in $QaOnly) {
                $qaArgs.Add('--only')
                $qaArgs.Add($sess)
            }
            if ($QaJobs -gt 0) {
                $qaArgs.Add('--jobs')
                $qaArgs.Add([string]$QaJobs)
            }
            if ($QaNoCache) {
                $qaArgs.Add('--no-cache')
            }
            $reusedBuild = ($null -ne $stateRef.Build)
            $bin = & $getSharedSimExe 'qa'
            if ($bin.ExitCode -ne 0) {
                $outcome.ExitCode = $bin.ExitCode
                return
            }
            $qaLock = $null
            $qaLockWaitS = 0.0
            $qaRunS = 0.0
            try {
                $qaLockSw = [System.Diagnostics.Stopwatch]::StartNew()
                $qaLock = Enter-QaRunLock -Label 'qa'
                $qaLockSw.Stop()
                $qaLockWaitS = [math]::Round($qaLockSw.Elapsed.TotalSeconds, 3)
                if ($null -eq $qaLock) {
                    [Console]::Out.WriteLine('[qa] FAIL: another qa replay still held the machine-wide qa lock after 60 min.')
                    $outcome.ExitCode = 1
                    return
                }
                $qaRunSw = [System.Diagnostics.Stopwatch]::StartNew()
                $outcome.ExitCode = Invoke-NativeStream -FilePath $bin.Exes[0] -ArgumentList @($qaArgs.ToArray())
                $qaRunSw.Stop()
                $qaRunS = [math]::Round($qaRunSw.Elapsed.TotalSeconds, 3)
            } finally {
                Exit-QaRunLock -Mutex $qaLock
            }
            $buildTag = if ($reusedBuild) { ('{0:F2}s (reused)' -f $bin.BuildSeconds) } else { ('{0:F2}s' -f $bin.BuildSeconds) }
            $copyTag = if ($reusedBuild) { ('{0:F2}s (reused)' -f $bin.CopySeconds) } else { ('{0:F2}s' -f $bin.CopySeconds) }
            [Console]::Out.WriteLine(('[qa] outer phases: build={0} | sandbox_copy={1} | build_lock={2:F2}s | qa_lock={3:F2}s | gh_sim={4:F2}s' -f $buildTag, $copyTag, $bin.BuildLockWaitSeconds, $qaLockWaitS, $qaRunS))
        }.GetNewClosure()

        'web-bench' = {
            param($outcome)
            if ([string]::IsNullOrWhiteSpace($EnvInfo.WebScenarioFile)) {
                [Console]::Out.WriteLine('[web-bench] FAIL: scratch\web_scenario_all.json not found in current tree or main checkout.')
                $outcome.ExitCode = 1
                return
            }
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[web-bench] FAIL: cargo not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $bin = & $getSharedSimExe 'web-bench'
            if ($bin.ExitCode -ne 0) {
                $outcome.ExitCode = $bin.ExitCode
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-File', (Join-Path $repoRoot 'scripts\web_bench.ps1'), '-Scenario', $EnvInfo.WebScenarioFile, '-SimExe', $bin.Exes[0])
        }.GetNewClosure()

        'provider-live' = {
            param($outcome)
            if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                [Console]::Out.WriteLine('[provider-live] FAIL: node not found on PATH.')
                $outcome.ExitCode = 1
                return
            }
            $outcome.ExitCode = Invoke-NativeStream -FilePath 'node' -ArgumentList @((Join-Path $repoRoot 'tests\provider_live_smoke.mjs'))
        }.GetNewClosure()
    }
}

function Invoke-SelfTest {
    $failures = New-Object System.Collections.Generic.List[string]

    function Assert-True {
        param([bool]$Condition, [string]$Label)
        if ($Condition) {
            $script:SelfTestPassed++
        } else {
            $script:SelfTestFailures.Add($Label)
            [Console]::Out.WriteLine("  [FAIL] $Label")
        }
    }

    $script:SelfTestPassed = 0
    $script:SelfTestFailures = $failures

    [Console]::Out.WriteLine('Running scripts/check.ps1 self-tests...')

    # 1. Path -> selected checks table
    $selectionCases = @(
        @{
            Name     = 'README only -> guards+audit only'
            Paths    = @('README.md')
            Expected = @('guards', 'audit')
            RecWb    = $false
        }
        @{
            Name     = 'extension/** -> ext-i18n, multimap-unit, provider-fixtures, ext-smoke + web-bench recommendation'
            Paths    = @('extension/popup.js')
            Expected = @('guards', 'audit', 'ext-i18n', 'multimap-unit', 'provider-fixtures', 'ext-smoke')
            RecWb    = $true
        }
        @{
            Name     = 'assets/locales/** -> ext-i18n, clippy, nextest (bundles are include_str! into gh-core)'
            Paths    = @('assets/locales/en.json')
            Expected = @('guards', 'audit', 'ext-i18n', 'clippy', 'nextest')
            RecWb    = $false
        }
        @{
            Name     = 'tests/verify_i18n_and_ext_v5.py -> ext-i18n'
            Paths    = @('tests/verify_i18n_and_ext_v5.py')
            Expected = @('guards', 'audit', 'ext-i18n')
            RecWb    = $false
        }
        @{
            Name     = 'assets/zoom_thumb_template.png -> clippy, nextest, frames, qa (CV template compiled into gh-cv)'
            Paths    = @('assets/zoom_thumb_template.png')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'frames', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/multimap_unit.mjs -> multimap-unit'
            Paths    = @('tests/multimap_unit.mjs')
            Expected = @('guards', 'audit', 'multimap-unit')
            RecWb    = $false
        }
        @{
            Name     = 'tests/fixtures/multimap/** -> multimap-unit, provider-fixtures'
            Paths    = @('tests/fixtures/multimap/transform_vectors.json')
            Expected = @('guards', 'audit', 'multimap-unit', 'provider-fixtures')
            RecWb    = $false
        }
        @{
            Name     = 'tests/provider_dom_fixtures.mjs -> provider-fixtures'
            Paths    = @('tests/provider_dom_fixtures.mjs')
            Expected = @('guards', 'audit', 'provider-fixtures')
            RecWb    = $false
        }
        @{
            Name     = 'tests/fixtures/providers/** -> provider-fixtures'
            Paths    = @('tests/fixtures/providers/appsample_state.json')
            Expected = @('guards', 'audit', 'provider-fixtures')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/src/map_bridge.rs -> multimap-unit, clippy, nextest, qa'
            Paths    = @('rust/crates/gh-core/src/map_bridge.rs')
            Expected = @('guards', 'audit', 'multimap-unit', 'clippy', 'nextest', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/extension_browser_smoke.mjs -> ext-smoke'
            Paths    = @('tests/extension_browser_smoke.mjs')
            Expected = @('guards', 'audit', 'ext-smoke')
            RecWb    = $false
        }
        @{
            Name     = 'tests/extension_dom_fixtures.mjs -> ext-smoke'
            Paths    = @('tests/extension_dom_fixtures.mjs')
            Expected = @('guards', 'audit', 'ext-smoke')
            RecWb    = $false
        }
        @{
            Name     = 'tests/fixtures/hoyolab_popup/** -> ext-smoke'
            Paths    = @('tests/fixtures/hoyolab_popup/en.html')
            Expected = @('guards', 'audit', 'ext-smoke')
            RecWb    = $false
        }
        @{
            Name     = 'rust/** (gh-hud) -> clippy, nextest only'
            Paths    = @('rust/crates/gh-hud/src/lib.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-net/** (sync_server) -> clippy, nextest, blackbox + web-bench rec'
            Paths    = @('rust/crates/gh-net/src/sync_server.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox')
            RecWb    = $true
        }
        @{
            Name     = 'rust/crates/gh-net/src/hd_assets* -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-net/src/hd_assets.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/tracking_loop.rs -> clippy, nextest, blackbox, qa + web-bench rec'
            Paths    = @('rust/crates/gh-app/src/tracking_loop.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $true
        }
        @{
            Name     = 'rust/crates/gh-app/src/callbacks.rs -> clippy, nextest, blackbox, qa + web-bench rec'
            Paths    = @('rust/crates/gh-app/src/callbacks.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $true
        }
        @{
            Name     = 'rust/crates/gh-app/src/state.rs (kept in qa) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/state.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/tracking_stack.rs (kept in qa) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/tracking_stack.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/mmap_view.rs (kept in qa) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/mmap_view.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/session_recorder.rs (kept in qa) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/session_recorder.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/diagnostics.rs (kept in qa: on the replay path) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/diagnostics.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/config_watcher.rs (qa-excluded) -> clippy, nextest, blackbox (no qa)'
            Paths    = @('rust/crates/gh-app/src/config_watcher.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/log_buffer.rs (kept in qa: on the replay path) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/log_buffer.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/main.rs (qa-excluded) -> clippy, nextest, blackbox (no qa)'
            Paths    = @('rust/crates/gh-app/src/main.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/minimap_recorder.rs (qa-excluded) -> clippy, nextest, blackbox (no qa)'
            Paths    = @('rust/crates/gh-app/src/minimap_recorder.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-app/src/updater.rs (kept in qa: on the replay path) -> clippy, nextest, blackbox, qa'
            Paths    = @('rust/crates/gh-app/src/updater.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'blackbox', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/src/cross_map_import.rs (qa-excluded) -> clippy, nextest (no qa)'
            Paths    = @('rust/crates/gh-core/src/cross_map_import.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/src/i18n.rs (qa-excluded locale-only) -> clippy, nextest (no qa)'
            Paths    = @('rust/crates/gh-core/src/i18n.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest')
            RecWb    = $false
        }
        @{
            Name     = 'assets/locales/vi.json (locale-only) -> ext-i18n, clippy, nextest (no qa)'
            Paths    = @('assets/locales/vi.json')
            Expected = @('guards', 'audit', 'ext-i18n', 'clippy', 'nextest')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/src/nav_controller.rs (kept in qa) -> clippy, nextest, qa'
            Paths    = @('rust/crates/gh-core/src/nav_controller.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-win32/src/win_ocr.rs (replay reads map names by OCR) -> clippy, nextest, qa'
            Paths    = @('rust/crates/gh-win32/src/win_ocr.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/test_blackbox_contracts.py -> blackbox'
            Paths    = @('tests/test_blackbox_contracts.py')
            Expected = @('guards', 'audit', 'blackbox')
            RecWb    = $false
        }
        @{
            Name     = 'tests/blackbox_contracts/** -> blackbox'
            Paths    = @('tests/blackbox_contracts/test_tier1_routes.py')
            Expected = @('guards', 'audit', 'blackbox')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-cv/** -> clippy, nextest, frames, qa'
            Paths    = @('rust/crates/gh-cv/src/locator.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'frames', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/** (non-ui_layout) -> clippy, nextest, qa'
            Paths    = @('rust/crates/gh-core/src/lib.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-core/src/ui_layout.rs -> clippy, nextest, frames, qa'
            Paths    = @('rust/crates/gh-core/src/ui_layout.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'frames', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'rust/crates/gh-sim/** -> clippy, nextest, frames, qa'
            Paths    = @('rust/crates/gh-sim/src/qa.rs')
            Expected = @('guards', 'audit', 'clippy', 'nextest', 'frames', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/frame_fixtures/** -> frames'
            Paths    = @('tests/frame_fixtures/21x9_2560x1080_hud_shift.json')
            Expected = @('guards', 'audit', 'frames')
            RecWb    = $false
        }
        @{
            Name     = 'tests/qa_baseline.json -> qa'
            Paths    = @('tests/qa_baseline.json')
            Expected = @('guards', 'audit', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/verified_gt.json -> qa'
            Paths    = @('tests/verified_gt.json')
            Expected = @('guards', 'audit', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'tests/scenarios/** -> qa'
            Paths    = @('tests/scenarios/map_switch.json')
            Expected = @('guards', 'audit', 'qa')
            RecWb    = $false
        }
        @{
            Name     = 'mixed paths (README + extension + gh-cv)'
            Paths    = @('README.md', 'extension/i18n.js', 'rust/crates/gh-cv/src/minimap_tracker.rs')
            Expected = @('guards', 'audit', 'ext-i18n', 'multimap-unit', 'clippy', 'nextest', 'frames', 'provider-fixtures', 'ext-smoke', 'qa')
            RecWb    = $true
        }
        @{
            Name     = 'Windows backslash separators'
            Paths    = @('extension\page_main.js', 'rust\crates\gh-net\src\hd_assets_cache.rs', 'tests\blackbox_contracts\sandbox.py', 'tests\scenarios\s1.json')
            Expected = @('guards', 'audit', 'ext-i18n', 'multimap-unit', 'clippy', 'nextest', 'provider-fixtures', 'ext-smoke', 'blackbox', 'qa')
            RecWb    = $true
        }
    )

    foreach ($tc in $selectionCases) {
        $sel = Select-CheckPlan -ChangedPaths $tc.Paths -Tier 'auto'
        $got = @($sel.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name })
        $gotStr = $got -join ','
        $expStr = $tc.Expected -join ','
        Assert-True ($gotStr -eq $expStr) "selection [$($tc.Name)]: expected=[$expStr] got=[$gotStr]"
        Assert-True ($sel.RecommendWebBench -eq $tc.RecWb) "selection [$($tc.Name)] RecommendWebBench: expected=$($tc.RecWb) got=$($sel.RecommendWebBench)"
    }

    # Tier full, -WebBench, -ProviderLive, explicit -Checks ordering
    $fullPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'full'
    $fullGot = (@($fullPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    $fullExp = 'guards,audit,ext-i18n,multimap-unit,clippy,nextest,frames,provider-fixtures,ext-smoke,blackbox,qa'
    Assert-True ($fullGot -eq $fullExp) "tier full without -WebBench/-ProviderLive: expected=[$fullExp] got=[$fullGot]"

    $fullWbPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'full' -WebBench
    $fullWbGot = (@($fullWbPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    $fullWbExp = "$fullExp,web-bench"
    Assert-True ($fullWbGot -eq $fullWbExp) "tier full with -WebBench: expected=[$fullWbExp] got=[$fullWbGot]"

    $fullPlPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'full' -ProviderLive
    $fullPlGot = (@($fullPlPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    $fullPlExp = "$fullExp,provider-live"
    Assert-True ($fullPlGot -eq $fullPlExp) "tier full with -ProviderLive: expected=[$fullPlExp] got=[$fullPlGot]"

    $fullBothPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'full' -WebBench -ProviderLive
    $fullBothGot = (@($fullBothPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    $fullBothExp = "$fullExp,web-bench,provider-live"
    Assert-True ($fullBothGot -eq $fullBothExp) "tier full with -WebBench and -ProviderLive: expected=[$fullBothExp] got=[$fullBothGot]"

    $autoWbPlan = Select-CheckPlan -ChangedPaths @('extension/popup.js') -Tier 'auto' -WebBench
    $autoWbGot = (@($autoWbPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    Assert-True ($autoWbGot -eq 'guards,audit,ext-i18n,multimap-unit,provider-fixtures,ext-smoke,web-bench') "auto with -WebBench: got=[$autoWbGot]"
    Assert-True (-not $autoWbPlan.RecommendWebBench) 'auto with -WebBench should not duplicate recommendation'

    $autoPlPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto' -ProviderLive
    $autoPlGot = (@($autoPlPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    Assert-True ($autoPlGot -eq 'guards,audit,provider-live') "auto with -ProviderLive: got=[$autoPlGot]"

    $explicitPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto' -ExplicitChecks @('qa,frames,guards', 'clippy,nextest')
    $explicitGot = (@($explicitPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    Assert-True ($explicitGot -eq 'guards,clippy,nextest,frames,qa') "explicit -Checks preserves fixed order (frames after nextest): got=[$explicitGot]"

    $explicitPlPlan = Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto' -ExplicitChecks @('provider-live,provider-fixtures,multimap-unit,guards')
    $explicitPlGot = (@($explicitPlPlan.Plan | Where-Object { $_.Selected } | ForEach-Object { $_.Name }) -join ',')
    Assert-True ($explicitPlGot -eq 'guards,multimap-unit,provider-fixtures,provider-live') "explicit -Checks preserves multimap/provider order: got=[$explicitPlGot]"

    # Extra args parser for repeatable -QaOnly, -QaJobs, -QaNoCache
    $parsedExtra = Parse-ExtraArgs -RawArgs @('-QaOnly', 'sess_A', '-QaOnly', 'sess_B,sess_C', '-QaOnly:sess_D', '-QaJobs', '4', '-QaNoCache')
    Assert-True (($parsedExtra.QaOnly -join ',') -eq 'sess_A,sess_B,sess_C,sess_D') "Parse-ExtraArgs repeatable -QaOnly: got=[$($parsedExtra.QaOnly -join ',')]"
    Assert-True ($parsedExtra.QaJobs -eq 4) "Parse-ExtraArgs -QaJobs: got=$($parsedExtra.QaJobs)"
    Assert-True ($parsedExtra.QaNoCache -eq $true) "Parse-ExtraArgs -QaNoCache: got=$($parsedExtra.QaNoCache)"
    $parsedExtraColon = Parse-ExtraArgs -RawArgs @('-QaJobs:2')
    Assert-True ($parsedExtraColon.QaJobs -eq 2 -and (-not $parsedExtraColon.QaNoCache)) "Parse-ExtraArgs -QaJobs:2: got jobs=$($parsedExtraColon.QaJobs) nocache=$($parsedExtraColon.QaNoCache)"
    $parsedHistDefault = Parse-ExtraArgs -RawArgs @('-History')
    Assert-True ($parsedHistDefault.ShowHistory -and $parsedHistDefault.HistoryCount -eq 10) "Parse-ExtraArgs -History defaults to 10: show=$($parsedHistDefault.ShowHistory) count=$($parsedHistDefault.HistoryCount)"
    $parsedHistSpace = Parse-ExtraArgs -RawArgs @('-History', '25')
    Assert-True ($parsedHistSpace.ShowHistory -and $parsedHistSpace.HistoryCount -eq 25) "Parse-ExtraArgs -History 25: count=$($parsedHistSpace.HistoryCount)"
    $parsedHistColon = Parse-ExtraArgs -RawArgs @('-History:5')
    Assert-True ($parsedHistColon.ShowHistory -and $parsedHistColon.HistoryCount -eq 5) "Parse-ExtraArgs -History:5: count=$($parsedHistColon.HistoryCount)"
    foreach ($badHist in @(@('-History', '0'), @('-History', '-2'), @('-History:abc'))) {
        $threw = $false
        try { $null = Parse-ExtraArgs -RawArgs $badHist } catch { $threw = $true }
        Assert-True $threw "Parse-ExtraArgs rejects invalid $($badHist -join ' ')"
    }

    # 2. Guards evaluation tests
    $gClean = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 26 -ChangedBaselineFiles @()
    Assert-True $gClean.Passed 'guards: clean state passes'

    $gTarget = Evaluate-Guards -RustTargetExists $true -BaseIgnoreCount 26 -CurrentIgnoreCount 26 -ChangedBaselineFiles @()
    Assert-True (-not $gTarget.Passed) 'guards: rust/target existing fails'

    $gIgnoreInc = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 27 -ChangedBaselineFiles @()
    Assert-True (-not $gIgnoreInc.Passed) "guards: $($script:RustIgnoreAttr) count increase fails"

    $gIgnoreDec = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 25 -ChangedBaselineFiles @()
    Assert-True $gIgnoreDec.Passed "guards: $($script:RustIgnoreAttr) count decrease passes"

    $gBaseFail = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 26 -ChangedBaselineFiles @('tests\qa_baseline.json')
    Assert-True (-not $gBaseFail.Passed) 'guards: qa_baseline.json change without -AllowBaselineChange fails'

    $gGtFail = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 26 -ChangedBaselineFiles @('tests/verified_gt.json')
    Assert-True (-not $gGtFail.Passed) 'guards: verified_gt.json change without -AllowBaselineChange fails'

    $gBaseAllow = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 26 -CurrentIgnoreCount 26 -ChangedBaselineFiles @('tests/qa_baseline.json') -AllowBaselineChange
    Assert-True $gBaseAllow.Passed 'guards: baseline change allowed with -AllowBaselineChange'
    Assert-True (($gBaseAllow.Notes -join ' ') -match '-AllowBaselineChange') 'guards: notes record -AllowBaselineChange usage'

    # Temp-dir tests for Count-RustIgnoreInDir and Read-CargoConfigValues (cleaned up in finally)
    $tmpRoot = Join-Path $env:TEMP ('gh_check_selftest_' + [Guid]::NewGuid().ToString('N'))
    try {
        $fakeRust = Join-Path $tmpRoot 'rust\crates\demo\src'
        New-Item -ItemType Directory -Path $fakeRust -Force | Out-Null
        $rsFile = Join-Path $fakeRust 'lib.rs'
        $ignAttr = $script:RustIgnoreAttr
        [System.IO.File]::WriteAllText($rsFile, "#[test]`n$ignAttr = ""slow""]`nfn a() {}`n$ignAttr]`nfn b() {}`n", [System.Text.Encoding]::UTF8)
        $cnt1 = Count-RustIgnoreInDir -RustDir (Join-Path $tmpRoot 'rust')
        Assert-True ($cnt1 -eq 2) "Count-RustIgnoreInDir initial count: expected=2 got=$cnt1"

        [System.IO.File]::AppendAllText($rsFile, "$ignAttr]`nfn c() {}`n", [System.Text.Encoding]::UTF8)
        $cnt2 = Count-RustIgnoreInDir -RustDir (Join-Path $tmpRoot 'rust')
        Assert-True ($cnt2 -eq 3) "Count-RustIgnoreInDir after adding ${ignAttr}: expected=3 got=$cnt2"

        $fakeCargoDir = Join-Path $tmpRoot '.cargo'
        New-Item -ItemType Directory -Path $fakeCargoDir -Force | Out-Null
        $fakeCargoToml = Join-Path $fakeCargoDir 'config.toml'
        $expectedTargetDir = [System.IO.Path]::GetFullPath((Join-Path $tmpRoot 'fake_cargo_target'))
        $escapedTargetDir = $expectedTargetDir.Replace('\', '\\')
        $tomlBody = @(
            '# synthetic config'
            '[build]'
            "target-dir = `"$escapedTargetDir`""
            ''
            '[target.x86_64-pc-windows-msvc]'
            'linker = "lld-link.exe"'
        ) -join "`n"
        [System.IO.File]::WriteAllText($fakeCargoToml, $tomlBody, [System.Text.Encoding]::UTF8)
        $parsedCargo = Read-CargoConfigValues -ConfigPath $fakeCargoToml
        Assert-True ($parsedCargo.TargetDir -eq $expectedTargetDir) "Read-CargoConfigValues target-dir: expected=$expectedTargetDir got=$($parsedCargo.TargetDir)"
        Assert-True ($parsedCargo.Linker -eq 'lld-link.exe') "Read-CargoConfigValues linker: got=$($parsedCargo.Linker)"

        # Per-worktree target names: stable across slash style / case / trailing separator (git worktree
        # list prints forward slashes), distinct for two worktrees with the same leaf name.
        $wtA = Get-WorktreeTargetName -RepoRoot 'C:/work/x/.t3/worktrees/Genshin-Helper/crew-abc'
        $wtB = Get-WorktreeTargetName -RepoRoot 'c:\WORK\x\.t3\worktrees\genshin-helper\CREW-ABC\'
        $wtC = Get-WorktreeTargetName -RepoRoot 'D:\other\crew-abc'
        Assert-True ($wtA -eq $wtB) "Get-WorktreeTargetName must ignore slash style/case: $wtA vs $wtB"
        Assert-True ($wtA -ne $wtC) "Get-WorktreeTargetName must differ for different paths with the same leaf: $wtA vs $wtC"
        Assert-True ($wtA -match '^crew-abc-[0-9a-f]{8}$') "Get-WorktreeTargetName format: $wtA"
    } finally {
        if (Test-Path -LiteralPath $tmpRoot) {
            Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    # 3. Runner tests (-Serial equivalence + parallel schedule + fail-fast + priority + buffering + history)
    $runnerPlan = (Select-CheckPlan -ChangedPaths @('rust/crates/gh-cv/src/lib.rs') -Tier 'auto').Plan
    # Selected: guards, audit, clippy, nextest, frames, qa

    $passInvoked = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
    $passExecs = @{}
    foreach ($name in $script:CheckOrder) {
        $n = $name
        $passExecs[$n] = {
            param($outcome)
            $passInvoked.Enqueue($n)
            $outcome.ExitCode = 0
        }.GetNewClosure()
    }
    $passRun = Invoke-CheckRunner -Plan $runnerPlan -Executors $passExecs -Quiet -Serial
    Assert-True ($passRun.ExitCode -eq 0) "runner serial all-pass: ExitCode expected=0 got=$($passRun.ExitCode)"
    Assert-True ($passRun.ResultLine -eq 'RESULT: PASS') "runner serial all-pass: ResultLine expected='RESULT: PASS' got='$($passRun.ResultLine)'"
    Assert-True ($passRun.SummaryLines[-1] -eq 'RESULT: PASS') "runner serial all-pass: last summary line is RESULT: PASS"
    Assert-True (($passInvoked.ToArray() -join ',') -eq 'guards,audit,clippy,nextest,frames,qa') "runner serial all-pass: invoked=[$($passInvoked.ToArray() -join ',')]"

    # Seeded fault under -Serial: flip clippy from 0 -> 1
    $failInvoked = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
    $failExecs = @{}
    foreach ($name in $script:CheckOrder) {
        $n = $name
        $failExecs[$n] = {
            param($outcome)
            $failInvoked.Enqueue($n)
            $outcome.ExitCode = if ($n -eq 'clippy') { 1 } else { 0 }
        }.GetNewClosure()
    }
    $failRun = Invoke-CheckRunner -Plan $runnerPlan -Executors $failExecs -Quiet -Serial
    Assert-True ($failRun.ExitCode -ne 0) "runner serial seeded-fault: ExitCode expected!=0 got=$($failRun.ExitCode)"
    Assert-True ($failRun.ResultLine -eq 'RESULT: FAIL (clippy)') "runner serial seeded-fault: ResultLine expected='RESULT: FAIL (clippy)' got='$($failRun.ResultLine)'"
    Assert-True ($failRun.SummaryLines[-1] -eq 'RESULT: FAIL (clippy)') "runner serial seeded-fault: last summary line is RESULT: FAIL (clippy)"
    Assert-True (($failInvoked.ToArray() -join ',') -eq 'guards,audit,clippy') "runner serial seeded-fault: stopped at clippy, invoked=[$($failInvoked.ToArray() -join ',')]"

    $statusByCheck = @{}
    foreach ($row in $failRun.Rows) {
        $statusByCheck[$row.Name] = $row.Status
    }
    Assert-True ($statusByCheck['guards'] -eq 'PASS') 'runner serial seeded-fault: guards=PASS'
    Assert-True ($statusByCheck['audit'] -eq 'PASS') 'runner serial seeded-fault: audit=PASS'
    Assert-True ($statusByCheck['ext-i18n'] -eq 'NOT SELECTED') 'runner serial seeded-fault: ext-i18n=NOT SELECTED'
    Assert-True ($statusByCheck['clippy'] -eq 'FAIL') 'runner serial seeded-fault: clippy=FAIL'
    Assert-True ($statusByCheck['nextest'] -eq 'NOT RUN') 'runner serial seeded-fault: nextest=NOT RUN'
    Assert-True ($statusByCheck['frames'] -eq 'NOT RUN') 'runner serial seeded-fault: frames=NOT RUN'
    Assert-True ($statusByCheck['qa'] -eq 'NOT RUN') 'runner serial seeded-fault: qa=NOT RUN'
    Assert-True ($passRun.ResultLine -ne $failRun.ResultLine -and $passRun.ExitCode -ne $failRun.ExitCode) 'runner seeded-fault: flipping fake step flips RESULT and exit code'

    # 3b. Parallel order & track rules (nextest never overlaps any other check)
    $fullSelPlan = (Select-CheckPlan -ChangedPaths @('README.md') -Tier 'full' -WebBench -ProviderLive).Plan
    $parTimings = [System.Collections.Concurrent.ConcurrentDictionary[string, object]]::new()
    $parSleeps = @{
        'guards' = 70; 'audit' = 70; 'ext-i18n' = 70; 'multimap-unit' = 70
        'clippy' = 40; 'nextest' = 50
        'frames' = 50; 'blackbox' = 50; 'qa' = 50
        'provider-fixtures' = 75; 'ext-smoke' = 75
        'web-bench' = 35; 'provider-live' = 35
    }
    $parExecs = @{}
    foreach ($name in $script:CheckOrder) {
        $n = $name
        $ms = $parSleeps[$n]
        $parExecs[$n] = {
            param($o)
            $t0 = [System.Diagnostics.Stopwatch]::GetTimestamp()
            Start-Sleep -Milliseconds $ms
            $t1 = [System.Diagnostics.Stopwatch]::GetTimestamp()
            $null = $parTimings.TryAdd($n, [PSCustomObject]@{ Start = $t0; End = $t1 })
            $o.ExitCode = 0
        }.GetNewClosure()
    }
    $parRun = Invoke-CheckRunner -Plan $fullSelPlan -Executors $parExecs -Quiet
    Assert-True ($parRun.Passed -and $parRun.ExitCode -eq 0) "parallel full: expected PASS, got $($parRun.ResultLine)"
    Assert-True ($parTimings.Count -eq $script:CheckOrder.Count) "parallel full: all $($script:CheckOrder.Count) checks ran (got $($parTimings.Count))"
    $overlaps = {
        param($a, $b)
        return ($a.Start -lt $b.End) -and ($b.Start -lt $a.End)
    }
    # Stage 1 checks must overlap each other and all finish before clippy
    $s1Names = @('guards', 'audit', 'ext-i18n', 'multimap-unit')
    $s1OverlapCount = 0
    for ($ai = 0; $ai -lt $s1Names.Count; $ai++) {
        Assert-True ($parTimings[$s1Names[$ai]].End -le $parTimings['clippy'].Start) "parallel Stage 1: $($s1Names[$ai]) ended before clippy started"
        for ($bi = $ai + 1; $bi -lt $s1Names.Count; $bi++) {
            if (& $overlaps $parTimings[$s1Names[$ai]] $parTimings[$s1Names[$bi]]) { $s1OverlapCount++ }
        }
    }
    Assert-True ($s1OverlapCount -ge 1) "parallel Stage 1: expected concurrent overlap (got $s1OverlapCount overlapping pairs)"
    Assert-True ($parTimings['clippy'].End -le $parTimings['nextest'].Start) 'parallel Stage 2->3: clippy finished before nextest started'
    $nextestOverlapped = $false
    foreach ($otherName in $script:CheckOrder) {
        if ($otherName -eq 'nextest') { continue }
        if (& $overlaps $parTimings['nextest'] $parTimings[$otherName]) { $nextestOverlapped = $true }
    }
    Assert-True (-not $nextestOverlapped) 'parallel Stage 3: nextest never overlapped any other check'
    Assert-True ($parTimings['nextest'].End -le $parTimings['frames'].Start -and $parTimings['nextest'].End -le $parTimings['provider-fixtures'].Start) 'parallel Stage 3->4: nextest ended before Stage 4 tracks'
    Assert-True ($parTimings['frames'].End -le $parTimings['blackbox'].Start -and $parTimings['blackbox'].End -le $parTimings['qa'].Start) 'parallel Stage 4 Rust track order: frames -> blackbox -> qa'
    Assert-True ($parTimings['provider-fixtures'].End -le $parTimings['ext-smoke'].Start) 'parallel Stage 4 Browser track order: provider-fixtures -> ext-smoke'
    $stage4CrossOverlap = (& $overlaps $parTimings['frames'] $parTimings['provider-fixtures']) -or (& $overlaps $parTimings['blackbox'] $parTimings['ext-smoke']) -or (& $overlaps $parTimings['frames'] $parTimings['ext-smoke']) -or (& $overlaps $parTimings['blackbox'] $parTimings['provider-fixtures'])
    Assert-True $stage4CrossOverlap 'parallel Stage 4: Rust track overlapped Browser track'
    Assert-True ($parTimings['qa'].End -le $parTimings['web-bench'].Start -and $parTimings['ext-smoke'].End -le $parTimings['web-bench'].Start) 'parallel Stage 4->5: Stage 4 completed before web-bench'
    Assert-True ($parTimings['web-bench'].End -le $parTimings['provider-live'].Start) 'parallel Stage 5->6: web-bench completed before provider-live'
    $parRowNames = (@($parRun.Rows | ForEach-Object { $_.Name }) -join ',')
    Assert-True ($parRowNames -eq ($script:CheckOrder -join ',')) "parallel summary preserves canonical order: [$parRowNames]"
    $parSummaryJoined = $parRun.SummaryLines -join "`n"
    Assert-True ($parSummaryJoined -match 'Wall time:\s+\d+\.\d{2}s\s+\|\s+Sum of steps:\s+\d+\.\d{2}s') 'summary prints Wall time next to Sum of steps'
    Assert-True ($parRun.WallSeconds -lt $parRun.SumOfStepsSeconds) "parallel WallSeconds ($($parRun.WallSeconds)s) < SumOfStepsSeconds ($($parRun.SumOfStepsSeconds)s)"

    # 3c. -Serial equivalence: exact canonical order, zero overlap, stop on first failure
    $serPlan = (Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto' -ExplicitChecks @('guards,audit,frames,provider-fixtures,ext-smoke,blackbox')).Plan
    $serTimings = [System.Collections.Concurrent.ConcurrentDictionary[string, object]]::new()
    $serOrder = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
    $serExecs = @{}
    foreach ($name in @('guards', 'audit', 'frames', 'provider-fixtures', 'ext-smoke', 'blackbox')) {
        $n = $name
        $serExecs[$n] = {
            param($o)
            $serOrder.Enqueue($n)
            $t0 = [System.Diagnostics.Stopwatch]::GetTimestamp()
            Start-Sleep -Milliseconds 15
            $t1 = [System.Diagnostics.Stopwatch]::GetTimestamp()
            $null = $serTimings.TryAdd($n, [PSCustomObject]@{ Start = $t0; End = $t1 })
            $o.ExitCode = 0
        }.GetNewClosure()
    }
    $serRun = Invoke-CheckRunner -Plan $serPlan -Executors $serExecs -Quiet -Serial
    Assert-True ($serRun.Passed -and ($serOrder.ToArray() -join ',') -eq 'guards,audit,frames,provider-fixtures,ext-smoke,blackbox') "serial equivalence order: [$($serOrder.ToArray() -join ',')]"
    $serOverlap = $false
    $serSeq = @('guards', 'audit', 'frames', 'provider-fixtures', 'ext-smoke', 'blackbox')
    for ($si = 0; $si -lt $serSeq.Count - 1; $si++) {
        if ($serTimings[$serSeq[$si]].End -gt $serTimings[$serSeq[$si + 1]].Start) { $serOverlap = $true }
    }
    Assert-True (-not $serOverlap) 'serial equivalence: zero overlap between consecutive checks'
    $serFailExecs = @{}
    $serFailInvoked = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
    foreach ($name in $serSeq) {
        $n = $name
        $serFailExecs[$n] = {
            param($o)
            $serFailInvoked.Enqueue($n)
            $o.ExitCode = if ($n -eq 'provider-fixtures') { 9 } else { 0 }
        }.GetNewClosure()
    }
    $serFailRun = Invoke-CheckRunner -Plan $serPlan -Executors $serFailExecs -Quiet -Serial
    $serFailMap = @{}; foreach ($r in $serFailRun.Rows) { $serFailMap[$r.Name] = $r.Status }
    Assert-True ($serFailRun.ExitCode -eq 9 -and $serFailRun.ResultLine -eq 'RESULT: FAIL (provider-fixtures)') "serial fail: got $($serFailRun.ResultLine) code=$($serFailRun.ExitCode)"
    Assert-True (($serFailInvoked.ToArray() -join ',') -eq 'guards,audit,frames,provider-fixtures') "serial fail stopped before ext-smoke/blackbox: [$($serFailInvoked.ToArray() -join ',')]"
    Assert-True ($serFailMap['ext-smoke'] -eq 'NOT RUN' -and $serFailMap['blackbox'] -eq 'NOT RUN') 'serial fail marks subsequent checks NOT RUN'

    # 3d. Fail-fast cancellation of running sibling + child/grandchild process-tree kill + NOT RUN marking
    $ffPlan = (Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto' -ExplicitChecks @('frames,blackbox,qa,provider-fixtures,ext-smoke')).Plan
    $ffDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-ff-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $ffDir | Out-Null
    try {
        # Direction A: provider-fixtures fails while frames runs a real child + grandchild pwsh tree
        $childPidFile = Join-Path $ffDir 'child.pid'
        $gcPidFile = Join-Path $ffDir 'gc.pid'
        $readyFile = Join-Path $ffDir 'ready'
        $gcCode = "[IO.File]::WriteAllText('$gcPidFile', [string]`$PID); [IO.File]::WriteAllText('$readyFile', '1'); Start-Sleep -Seconds 60"
        $gcEnc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($gcCode))
        $cCode = "[IO.File]::WriteAllText('$childPidFile', [string]`$PID); Start-Process -FilePath pwsh -ArgumentList @('-NoProfile','-EncodedCommand','$gcEnc') -WindowStyle Hidden; Start-Sleep -Seconds 60"
        $cEnc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($cCode))

        $ffInvoked = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
        $ffExecsA = @{
            'frames' = {
                param($o)
                $ffInvoked.Enqueue('frames')
                $o.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-EncodedCommand', $cEnc)
            }.GetNewClosure()
            'provider-fixtures' = {
                param($o)
                $ffInvoked.Enqueue('provider-fixtures')
                $dl = [DateTime]::UtcNow.AddSeconds(120)
                while (-not (Test-Path -LiteralPath $readyFile) -and [DateTime]::UtcNow -lt $dl) { Start-Sleep -Milliseconds 20 }
                $o.ExitCode = 7
            }.GetNewClosure()
            'ext-smoke' = { param($o) $ffInvoked.Enqueue('ext-smoke'); $o.ExitCode = 0 }.GetNewClosure()
            'blackbox'  = { param($o) $ffInvoked.Enqueue('blackbox'); $o.ExitCode = 0 }.GetNewClosure()
            'qa'        = { param($o) $ffInvoked.Enqueue('qa'); $o.ExitCode = 0 }.GetNewClosure()
        }
        $ffSwA = [System.Diagnostics.Stopwatch]::StartNew()
        $ffRunA = Invoke-CheckRunner -Plan $ffPlan -Executors $ffExecsA -Quiet
        $ffSwA.Stop()
        # The child tree sleeps 60 s: a runner that failed to kill it would only return once it exits by itself.
        Assert-True ($ffSwA.Elapsed.TotalSeconds -lt 30) "fail-fast A: cancelled sibling tree promptly (runner returned after $([math]::Round($ffSwA.Elapsed.TotalSeconds, 1)) s, child tree sleeps 60 s)"
        $ffMapA = @{}; foreach ($r in $ffRunA.Rows) { $ffMapA[$r.Name] = $r.Status }
        Assert-True ($ffRunA.ExitCode -eq 7 -and $ffRunA.ResultLine -eq 'RESULT: FAIL (provider-fixtures)') "fail-fast A: expected FAIL (provider-fixtures) exit=7, got $($ffRunA.ResultLine) exit=$($ffRunA.ExitCode)"
        Assert-True ($ffMapA['frames'] -eq 'CANCELLED') "fail-fast A: frames should be CANCELLED (got $($ffMapA['frames']))"
        Assert-True ($ffMapA['provider-fixtures'] -eq 'FAIL') "fail-fast A: provider-fixtures should be FAIL (got $($ffMapA['provider-fixtures']))"
        Assert-True ($ffMapA['ext-smoke'] -eq 'NOT RUN' -and $ffMapA['blackbox'] -eq 'NOT RUN' -and $ffMapA['qa'] -eq 'NOT RUN') 'fail-fast A: unstarted checks marked NOT RUN'
        $ranSetA = @($ffInvoked.ToArray())
        Assert-True (($ranSetA -notcontains 'ext-smoke') -and ($ranSetA -notcontains 'blackbox') -and ($ranSetA -notcontains 'qa')) 'fail-fast A: unstarted checks never invoked'

        $cPid = if (Test-Path -LiteralPath $childPidFile) { [int]([IO.File]::ReadAllText($childPidFile).Trim()) } else { 0 }
        $gPid = if (Test-Path -LiteralPath $gcPidFile) { [int]([IO.File]::ReadAllText($gcPidFile).Trim()) } else { 0 }
        Assert-True ($cPid -gt 0 -and $gPid -gt 0) "fail-fast A: spawned child=$cPid and grandchild=$gPid"
        # Event-driven: wait for each process to exit (the tree kill is asynchronous and slow on a loaded
        # machine). Both sleep 60 s, so a tree that was not killed still fails well within the 30 s wait.
        $cProc = if ($cPid -gt 0) { Get-Process -Id $cPid -ErrorAction SilentlyContinue } else { $null }
        $cAlive = ($null -ne $cProc -and -not $cProc.WaitForExit(30000))
        $gProc = if ($gPid -gt 0) { Get-Process -Id $gPid -ErrorAction SilentlyContinue } else { $null }
        $gAlive = ($null -ne $gProc -and -not $gProc.WaitForExit(30000))
        Assert-True ((-not $cAlive) -and (-not $gAlive)) "fail-fast A: killed sibling process tree (childAlive=$cAlive grandchildAlive=$gAlive)"

        # Direction B: frames fails while provider-fixtures is running
        $pfStarted = Join-Path $ffDir 'pf_started'
        $pfSleepCode = "[IO.File]::WriteAllText('$pfStarted', '1'); Start-Sleep -Seconds 60"
        $pfSleepEnc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($pfSleepCode))
        $ffExecsB = @{
            'frames' = {
                param($o)
                $dl = [DateTime]::UtcNow.AddSeconds(120)
                while (-not (Test-Path -LiteralPath $pfStarted) -and [DateTime]::UtcNow -lt $dl) { Start-Sleep -Milliseconds 20 }
                $o.ExitCode = 5
            }.GetNewClosure()
            'provider-fixtures' = {
                param($o)
                $o.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-EncodedCommand', $pfSleepEnc)
            }.GetNewClosure()
            'ext-smoke' = { param($o) $o.ExitCode = 0 }.GetNewClosure()
            'blackbox'  = { param($o) $o.ExitCode = 0 }.GetNewClosure()
            'qa'        = { param($o) $o.ExitCode = 0 }.GetNewClosure()
        }
        $ffSwB = [System.Diagnostics.Stopwatch]::StartNew()
        $ffRunB = Invoke-CheckRunner -Plan $ffPlan -Executors $ffExecsB -Quiet
        $ffSwB.Stop()
        Assert-True ($ffSwB.Elapsed.TotalSeconds -lt 30) "fail-fast B: cancelled running provider-fixtures promptly (runner returned after $([math]::Round($ffSwB.Elapsed.TotalSeconds, 1)) s, its child sleeps 60 s)"
        $ffMapB = @{}; foreach ($r in $ffRunB.Rows) { $ffMapB[$r.Name] = $r.Status }
        Assert-True ($ffRunB.ExitCode -eq 5 -and $ffRunB.ResultLine -eq 'RESULT: FAIL (frames)') "fail-fast B: expected FAIL (frames) exit=5, got $($ffRunB.ResultLine) exit=$($ffRunB.ExitCode)"
        Assert-True ($ffMapB['provider-fixtures'] -eq 'CANCELLED') "fail-fast B: provider-fixtures CANCELLED (got $($ffMapB['provider-fixtures']))"
        Assert-True ($ffMapB['ext-smoke'] -eq 'NOT RUN' -and $ffMapB['blackbox'] -eq 'NOT RUN' -and $ffMapB['qa'] -eq 'NOT RUN') 'fail-fast B: unstarted checks marked NOT RUN'
    } finally {
        Remove-Item -LiteralPath $ffDir -Recurse -Force -ErrorAction SilentlyContinue
    }

    # 3e. Priority + CPU affinity isolation: Rust-track children get BelowNormal and reserve >=4 CPUs while browser track runs; browser stays Normal without Idle demotion
    Initialize-CheckRuntime
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0xFFFFFF, 4, 2) -eq [uint64]0xFFFFF) 'affinity: 24 CPUs reserves 4 -> 0xFFFFF (20 CPUs)'
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0xFF, 4, 2) -eq [uint64]0xF) 'affinity: 8 CPUs reserves 4 -> 0xF (4 CPUs)'
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0x3F, 4, 2) -eq [uint64]0x3) 'affinity: 6 CPUs reserves 4 -> 0x3 (2 CPUs)'
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0xF, 4, 2) -eq [uint64]0x3) 'affinity: 4 CPUs clamps at min 2 -> 0x3'
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0x3, 4, 2) -eq [uint64]0) 'affinity: 2 CPUs returns 0 (unrestricted)'
    Assert-True ([GenshinCheck.JobHelper]::ComputeReservedAffinityMask([uint64]0xFF00, 4, 2) -eq [uint64]0x0F00) 'affinity: preserves subset of non-contiguous parent mask'

    $prioPlan = @(
        [PSCustomObject]@{ Name = 'frames'; Selected = $true; Reason = 'selftest' }
        [PSCustomObject]@{ Name = 'provider-fixtures'; Selected = $true; Reason = 'selftest' }
    )
    $prioDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-prio-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $prioDir | Out-Null
    try {
        $pFramesReady = Join-Path $prioDir 'frames_ready'
        $pBrowserReady = Join-Path $prioDir 'browser_ready'
        $workerSelfPrio = [System.Collections.Concurrent.ConcurrentDictionary[string, string]]::new()
        $curProc = [System.Diagnostics.Process]::GetCurrentProcess()
        $prioBefore = $curProc.PriorityClass
        $parentMaskU64 = [uint64]$curProc.ProcessorAffinity.ToInt64()
        $parentMaskHex = $parentMaskU64.ToString('X')
        $expectedRustMask = [GenshinCheck.JobHelper]::ComputeReservedAffinityMask($parentMaskU64, $script:BrowserReservedCpus, $script:MinRustCpus)
        $expectedRustHex = if ($expectedRustMask -gt 0) { $expectedRustMask.ToString('X') } else { $parentMaskHex }

        $prioExecs = @{
            'frames' = {
                param($o)
                $null = [IO.File]::WriteAllText($pFramesReady, '1')
                $dl = [DateTime]::UtcNow.AddSeconds(120)
                while (-not (Test-Path -LiteralPath $pBrowserReady) -and [DateTime]::UtcNow -lt $dl) { Start-Sleep -Milliseconds 10 }
                $null = $workerSelfPrio.TryAdd('frames', [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass.ToString())
                $childCmd = '$c=[Diagnostics.Process]::GetCurrentProcess(); $cs="$($c.PriorityClass):0x$($c.ProcessorAffinity.ToInt64().ToString(''X''))"; pwsh -NoProfile -Command ''$g=[Diagnostics.Process]::GetCurrentProcess(); Write-Output ("grand=$($g.PriorityClass):0x$($g.ProcessorAffinity.ToInt64().ToString(''''X''''))")'' | ForEach-Object { Write-Output "$cs $_" }'
                $o.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-Command', $childCmd)
            }.GetNewClosure()
            'provider-fixtures' = {
                param($o)
                $null = [IO.File]::WriteAllText($pBrowserReady, '1')
                $dl = [DateTime]::UtcNow.AddSeconds(120)
                while (-not (Test-Path -LiteralPath $pFramesReady) -and [DateTime]::UtcNow -lt $dl) { Start-Sleep -Milliseconds 10 }
                $null = $workerSelfPrio.TryAdd('provider-fixtures', [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass.ToString())
                $bCmd = '$b=[Diagnostics.Process]::GetCurrentProcess(); if ($b.PriorityClass -eq ''Normal'') { $b.PriorityClass = ''Idle'' }; $bFresh=[Diagnostics.Process]::GetCurrentProcess(); Write-Output "$($bFresh.PriorityClass):0x$($bFresh.ProcessorAffinity.ToInt64().ToString(''X''))"'
                $o.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-Command', $bCmd)
            }.GetNewClosure()
        }
        $prioWriter = New-Object System.IO.StringWriter
        $prioRun = Invoke-CheckRunner -Plan $prioPlan -Executors $prioExecs -LowPriorityChecks $script:LowPriorityChecks -OutputWriter $prioWriter
        $prioAfter = [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass
        $prioText = $prioWriter.ToString()
        $prioBlocks = @{}
        $curPrioCheck = $null
        foreach ($line in ($prioText -split "`r?`n")) {
            if ($line -match '^===> \[([^\]]+)\]') { $curPrioCheck = $Matches[1]; continue }
            if ($line -match '^=== Check Summary ===') { $curPrioCheck = $null; continue }
            if ($null -ne $curPrioCheck -and -not [string]::IsNullOrWhiteSpace($line)) { $prioBlocks[$curPrioCheck] = $line.Trim() }
        }
        $expectedFramesLine = "BelowNormal:0x$expectedRustHex grand=BelowNormal:0x$expectedRustHex"
        $expectedBrowserLine = "$($prioBefore):0x$parentMaskHex"
        Assert-True ($prioRun.Passed) 'priority isolation run passed'
        Assert-True ($prioBlocks['frames'] -eq $expectedFramesLine) "priority+affinity: frames child+grandchild match '$expectedFramesLine' (got '$($prioBlocks['frames'])')"
        Assert-True ($prioBlocks['provider-fixtures'] -eq $expectedBrowserLine) "priority+affinity: concurrent browser child stays pinned '$expectedBrowserLine' even after Idle request (got '$($prioBlocks['provider-fixtures'])')"
        Assert-True ($workerSelfPrio['frames'] -eq $prioBefore.ToString() -and $workerSelfPrio['provider-fixtures'] -eq $prioBefore.ToString()) "priority: coordinator/pwsh stayed $prioBefore during parallel execution"
        Assert-True ($prioAfter -eq $prioBefore) "priority: runner stayed $prioBefore after execution (got $prioAfter)"

        $soloWriter = New-Object System.IO.StringWriter
        $soloPlan = @([PSCustomObject]@{ Name = 'frames'; Selected = $true; Reason = 'selftest' })
        $soloExecs = @{
            'frames' = {
                param($o)
                $o.ExitCode = Invoke-NativeStream -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-Command', '$p=[Diagnostics.Process]::GetCurrentProcess(); Write-Output "$($p.PriorityClass):0x$($p.ProcessorAffinity.ToInt64().ToString(''X''))"')
            }.GetNewClosure()
        }
        $soloRun = Invoke-CheckRunner -Plan $soloPlan -Executors $soloExecs -LowPriorityChecks $script:LowPriorityChecks -OutputWriter $soloWriter
        $soloFramesLine = ''
        $inSoloFrames = $false
        foreach ($line in ($soloWriter.ToString() -split "`r?`n")) {
            if ($line -match '^===> \[frames\]') { $inSoloFrames = $true; continue }
            if ($inSoloFrames -and $line -match '^===>|^=== Check Summary') { break }
            if ($inSoloFrames -and -not [string]::IsNullOrWhiteSpace($line)) { $soloFramesLine = $line.Trim() }
        }
        Assert-True ($soloRun.Passed -and $soloFramesLine -eq "BelowNormal:0x$parentMaskHex") "affinity (solo Rust without browser track): keeps full mask 'BelowNormal:0x$parentMaskHex' (got '$soloFramesLine')"

        $normWriter = New-Object System.IO.StringWriter
        $null = Invoke-CheckRunner -Plan $prioPlan -Executors $prioExecs -LowPriorityChecks @() -OutputWriter $normWriter
        $normFramesLine = ''
        $inFrames = $false
        foreach ($line in ($normWriter.ToString() -split "`r?`n")) {
            if ($line -match '^===> \[frames\]') { $inFrames = $true; continue }
            if ($inFrames -and $line -match '^===>|^=== Check Summary') { break }
            if ($inFrames -and -not [string]::IsNullOrWhiteSpace($line)) { $normFramesLine = $line.Trim() }
        }
        Assert-True ($normFramesLine -like "$($prioBefore):0x*") "priority (-NormalPriority): frames child keeps $prioBefore (got '$normFramesLine')"
    } finally {
        Remove-Item -LiteralPath $prioDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    Assert-True (@(@('clippy', 'nextest', 'frames', 'qa') | Where-Object { $script:LowPriorityChecks -notcontains $_ }).Count -eq 0) 'priority: clippy, nextest, frames, qa are low-priority checks'
    Assert-True (@(@('ext-smoke', 'provider-fixtures', 'provider-live', 'blackbox', 'web-bench') | Where-Object { $script:LowPriorityChecks -contains $_ }).Count -eq 0) 'priority: browser/timing checks stay at normal priority'
    Assert-True (@(@('provider-fixtures', 'ext-smoke', 'provider-live', 'web-bench') | Where-Object { $script:BrowserTrackChecks -notcontains $_ }).Count -eq 0) 'affinity: browser-track list covers all browser checks'
    Assert-True ($script:RustTrackChecks -contains 'blackbox' -and $script:RustTrackChecks -contains 'frames' -and $script:RustTrackChecks -contains 'qa') 'affinity: rust-track list covers frames, blackbox, qa'

    # 3f. Non-interleaved buffered output across 4 concurrent Stage 1 checks
    $bufPlan = (Select-CheckPlan -ChangedPaths @('extension/popup.js') -Tier 'auto' -ExplicitChecks @('guards,audit,ext-i18n,multimap-unit')).Plan
    $bufExecs = @{}
    foreach ($name in @('guards', 'audit', 'ext-i18n', 'multimap-unit')) {
        $n = $name
        $bufExecs[$n] = {
            param($o)
            for ($li = 0; $li -lt 20; $li++) {
                [Console]::Out.WriteLine("[$n] line $li")
                Start-Sleep -Milliseconds 3
            }
            $o.ExitCode = 0
        }.GetNewClosure()
    }
    $bufWriter = New-Object System.IO.StringWriter
    $bufRun = Invoke-CheckRunner -Plan $bufPlan -Executors $bufExecs -OutputWriter $bufWriter
    Assert-True $bufRun.Passed 'buffered output run passed'
    $blockLines = @{}
    $activeBlock = $null
    foreach ($ln in ($bufWriter.ToString() -split "`r?`n")) {
        if ($ln -match '^===> \[([^\]]+)\]') {
            $activeBlock = $Matches[1]
            $blockLines[$activeBlock] = New-Object System.Collections.Generic.List[string]
            continue
        }
        if ($ln -match '^=== Check Summary ===') {
            $activeBlock = $null
            continue
        }
        if ($null -ne $activeBlock -and -not [string]::IsNullOrWhiteSpace($ln)) {
            $blockLines[$activeBlock].Add($ln)
        }
    }
    foreach ($bn in @('guards', 'audit', 'ext-i18n', 'multimap-unit')) {
        $gotLines = if ($blockLines.ContainsKey($bn)) { @($blockLines[$bn].ToArray()) } else { @() }
        $allOwned = ($gotLines.Count -eq 20)
        if ($allOwned) {
            for ($li = 0; $li -lt 20; $li++) {
                if ($gotLines[$li] -ne "[$bn] line $li") { $allOwned = $false; break }
            }
        }
        Assert-True $allOwned "non-interleaved output [$bn]: expected 20 contiguous ordered lines, got $($gotLines.Count)"
    }

    # 3g. History line format, QA cache parsing, and -History table rendering
    $qaParsed = Parse-QaCacheFromOutput -Text "Scenarios: pass 11 | fail 0`nTổng: 28/28 ĐẠT | thời gian: 1.9s | jobs: 6 | cache: 28/28 | baseline: tests/qa_baseline.json"
    Assert-True ($qaParsed.Text -eq '28/28' -and $qaParsed.Hits -eq 28 -and $qaParsed.Total -eq 28) "Parse-QaCacheFromOutput extracts 28/28 (got $($qaParsed.Text))"
    $qaParsedEmpty = Parse-QaCacheFromOutput -Text 'no cache metric printed'
    Assert-True ($null -eq $qaParsedEmpty.Text -and $null -eq $qaParsedEmpty.Hits -and $null -eq $qaParsedEmpty.Total) 'Parse-QaCacheFromOutput returns null when cache line absent'

    $qaCapPlan = @(
        [PSCustomObject]@{ Name = 'qa'; Selected = $true; Reason = 'selftest' }
    )
    $qaCapExecs = @{
        'qa' = { param($o) [Console]::Out.WriteLine('Tổng: 18/18 ĐẠT | thời gian: 2.1s | jobs: 8 | cache: 17/29 | baseline: tests/qa_baseline.json'); $o.ExitCode = 0 }
    }
    $qaCapRun = Invoke-CheckRunner -Plan $qaCapPlan -Executors $qaCapExecs -Quiet
    Assert-True ($qaCapRun.QaCacheText -eq '17/29' -and $qaCapRun.QaCacheHits -eq 17 -and $qaCapRun.QaCacheTotal -eq 29) "runner parses qa cache from output (got $($qaCapRun.QaCacheText))"

    $histDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-hist-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $histDir | Out-Null
    try {
        $histFile = Join-Path $histDir 'check_history.jsonl'
        for ($hi = 1; $hi -le 3; $hi++) {
            $rec = New-CheckHistoryRecord `
                -RunResult $qaCapRun `
                -Tier 'full' `
                -ExplicitChecks @() `
                -Serial:($hi -eq 1) `
                -GitSha ('deadbe' + $hi) `
                -Worktree 'crew-selftest-wt' `
                -Timestamp ("2026-12-03T01:0${hi}:00+07:00")
            Write-CheckHistoryEntry -Record $rec -HistoryPath $histFile
        }
        $rawHistLines = @([System.IO.File]::ReadAllLines($histFile, [System.Text.Encoding]::UTF8) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
        Assert-True ($rawHistLines.Count -eq 3) "history jsonl has 3 lines (got $($rawHistLines.Count))"
        $histRawAll = $rawHistLines -join "`n"
        Assert-True ($histRawAll -notmatch '[A-Za-z]:[\\/]Users[\\/]') 'history jsonl contains zero personal user paths'
        $obj3 = $rawHistLines[2] | ConvertFrom-Json
        Assert-True (
            $obj3.git_sha -eq 'deadbe3' -and
            $obj3.worktree -eq 'crew-selftest-wt' -and
            $obj3.tier -eq 'full' -and
            $obj3.mode -eq 'parallel' -and
            $obj3.result -eq 'PASS' -and
            $null -ne $obj3.wall_seconds -and
            $null -ne $obj3.sum_seconds -and
            $obj3.qa_cache -eq '17/29' -and
            $obj3.qa_cache_hits -eq 17 -and
            $obj3.qa_cache_total -eq 29 -and
            $obj3.checks.qa.status -eq 'PASS' -and
            $null -ne $obj3.checks.qa.seconds
        ) 'history JSON line contains all required fields and qa cache hits'
        $lastTwo = @(Read-CheckHistory -HistoryPath $histFile -Count 2)
        Assert-True ($lastTwo.Count -eq 2 -and $lastTwo[0].git_sha -eq 'deadbe2' -and $lastTwo[1].git_sha -eq 'deadbe3') 'Read-CheckHistory returns last N entries'
        $tableLines = @(Format-CheckHistoryTable -Records $lastTwo)
        Assert-True ($tableLines.Count -eq 4 -and $tableLines[0] -match 'Timestamp' -and $tableLines[0] -match 'Wall' -and $tableLines[0] -match 'QA Cache' -and $tableLines[3] -match 'deadbe3' -and $tableLines[3] -match '17/29') 'Format-CheckHistoryTable renders header and last N rows cleanly'
        Assert-True ($tableLines[3] -match '2026-12-03 01:03:00') "Format-CheckHistoryTable preserves ISO month/day without locale swap (got '$($tableLines[3])')"

        [System.IO.File]::AppendAllText($histFile, "{not-valid-json}`n", [System.Text.UTF8Encoding]::new($false))
        $errCapture = [System.IO.StringWriter]::new()
        $prevErr = [Console]::Error
        [Console]::SetError($errCapture)
        try {
            $validAfterCorrupt = @(Read-CheckHistory -HistoryPath $histFile -Count 10)
        } finally {
            [Console]::SetError($prevErr)
        }
        $errText = $errCapture.ToString()
        Assert-True ($validAfterCorrupt.Count -eq 3 -and $errText -match '\[history\] skipped 1 malformed line\(s\)') "Read-CheckHistory warns and skips malformed lines (err='$($errText.Trim())')"
    } finally {
        Remove-Item -LiteralPath $histDir -Recurse -Force -ErrorAction SilentlyContinue
    }

    # 3h. Worker Runspace script-constant resolution (Evaluate-Guards & Count-RustIgnoreInDir)
    $wgDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-wg-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path (Join-Path $wgDir 'rust\src') -Force | Out-Null
    try {
        $wgIgn = $script:RustIgnoreAttr
        [IO.File]::WriteAllText((Join-Path $wgDir 'rust\src\lib.rs'), "$wgIgn]`nfn x() {}`n", [Text.Encoding]::UTF8)
        $wgPlan = (Select-CheckPlan -ChangedPaths @('README.md') -Tier 'auto').Plan
        $wgResOut = [System.Collections.Concurrent.ConcurrentDictionary[string, object]]::new()
        $wgExecs = @{
            'guards' = {
                param($o)
                $cnt = Count-RustIgnoreInDir -RustDir (Join-Path $wgDir 'rust')
                $ev = Evaluate-Guards -RustTargetExists $false -BaseIgnoreCount 1 -CurrentIgnoreCount $cnt -ChangedBaselineFiles @()
                $null = $wgResOut.TryAdd('cnt', $cnt)
                $null = $wgResOut.TryAdd('passed', $ev.Passed)
                $o.ExitCode = if ($cnt -eq 1 -and $ev.Passed) { 0 } else { 1 }
            }.GetNewClosure()
            'audit' = { param($o) $o.ExitCode = 0 }.GetNewClosure()
        }
        $wgRun = Invoke-CheckRunner -Plan $wgPlan -Executors $wgExecs -Quiet
        Assert-True ($wgRun.Passed -and $wgResOut['cnt'] -eq 1 -and $wgResOut['passed']) "worker Runspace script constants: guards Count-RustIgnoreInDir=$($wgResOut['cnt']) Evaluate-Guards=$($wgResOut['passed'])"
    } finally {
        Remove-Item -LiteralPath $wgDir -Recurse -Force -ErrorAction SilentlyContinue
    }

    # qa lock: while another process holds it, a second qa waits (here: times out); once released it enters.
    $lockName = 'Local\GenshinHelperCheckQaRun-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
    $sigDir = Join-Path ([System.IO.Path]::GetTempPath()) ('gh-qa-lock-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $sigDir | Out-Null
    $heldFile = Join-Path $sigDir 'held'
    $releaseFile = Join-Path $sigDir 'release'
    $holderScript = @"
`$m = [System.Threading.Mutex]::new(`$false, '$lockName')
`$null = `$m.WaitOne()
New-Item -ItemType File -Path '$heldFile' | Out-Null
`$deadline = [DateTime]::UtcNow.AddSeconds(180)
while (-not (Test-Path '$releaseFile') -and [DateTime]::UtcNow -lt `$deadline) { Start-Sleep -Milliseconds 50 }
`$m.ReleaseMutex()
`$m.Dispose()
"@
    $holder = Start-Process -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-Command', $holderScript) -PassThru -WindowStyle Hidden
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(120)
        while (-not (Test-Path $heldFile) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
        Assert-True (Test-Path $heldFile) 'qa lock: holder process acquired the lock'
        $blocked = Enter-QaRunLock -Label 'qa-selftest' -Timeout ([TimeSpan]::FromMilliseconds(300)) -MutexName $lockName
        Assert-True ($null -eq $blocked) 'qa lock: second qa cannot enter while another holds it'
        Exit-QaRunLock -Mutex $blocked
        New-Item -ItemType File -Path $releaseFile | Out-Null
        $got = Enter-QaRunLock -Label 'qa-selftest' -Timeout ([TimeSpan]::FromSeconds(30)) -MutexName $lockName
        Assert-True ($null -ne $got) 'qa lock: second qa enters once the holder releases'
        Exit-QaRunLock -Mutex $got
    } finally {
        if (-not $holder.HasExited) {
            New-Item -ItemType File -Path $releaseFile -Force | Out-Null
            $null = $holder.WaitForExit(10000)
        }
        Remove-Item -LiteralPath $sigDir -Recurse -Force -ErrorAction SilentlyContinue
    }

    # bump_version.py --self-test: parity, mismatch, stray-literal, and roundtrip checks
    $selfRepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    $selfMainCo = Resolve-MainCheckout -RepoRoot $selfRepoRoot
    $selfPy = Resolve-FallbackPath -RepoRoot $selfRepoRoot -MainCheckout $selfMainCo -RelativePath '.venv\Scripts\python.exe' -PathType 'Leaf'
    if ([string]::IsNullOrWhiteSpace($selfPy)) {
        Assert-True $false 'version-sync: .venv\Scripts\python.exe missing for bump_version.py --self-test'
    } else {
        & $selfPy -I (Join-Path $selfRepoRoot 'scripts\bump_version.py') --self-test --repo $selfRepoRoot *> $null
        Assert-True ($LASTEXITCODE -eq 0) "version-sync: bump_version.py --self-test passed (exit=$LASTEXITCODE)"
    }

    if ($failures.Count -eq 0) {
        [Console]::Out.WriteLine("All $($script:SelfTestPassed) assertions passed.")
        [Console]::Out.WriteLine('SELFTEST PASS')
        return 0
    } else {
        [Console]::Out.WriteLine("$($failures.Count) assertion(s) failed ($($script:SelfTestPassed) passed).")
        [Console]::Out.WriteLine('SELFTEST FAIL')
        return 1
    }
}

# --- Main Entrypoint ---
try {
    $extra = Parse-ExtraArgs -RawArgs $args
    $qaOnlyList = @($extra.QaOnly)
    $qaJobs = [int]$extra.QaJobs
    $qaNoCache = [bool]$extra.QaNoCache
    $explicitChecks = @(Normalize-CheckNames -RawChecks $Checks)
} catch {
    [Console]::Error.WriteLine("[check.ps1] ERROR: $($_.Exception.Message)")
    exit 2
}

if ($extra.ShowHistory) {
    $historyLines = Format-CheckHistoryTable -Records @(Read-CheckHistory -Count $extra.HistoryCount)
    foreach ($hl in $historyLines) {
        [Console]::Out.WriteLine($hl)
    }
    exit 0
}

if ($PruneWorktreeTargets) {
    # Delete <shared CARGO_TARGET_DIR>\worktrees\<name> folders whose linked worktree no longer exists.
    $pruneRoot = [System.IO.Path]::GetFullPath($PSScriptRoot + '\..')
    $mainCo = Resolve-MainCheckout -RepoRoot $pruneRoot
    $null = Resolve-CheckEnvironment -RepoRoot $mainCo
    # The main checkout usually gets its target dir from its own .cargo/config.toml, not the env var.
    $sharedTargetDir = Resolve-CargoTargetDirectory -RepoRoot $mainCo
    $wtRoot = Join-Path $sharedTargetDir 'worktrees'
    if (-not (Test-Path -LiteralPath $wtRoot -PathType Container)) {
        [Console]::Out.WriteLine("[prune] $wtRoot does not exist; nothing to prune.")
        exit 0
    }
    $live = @{}
    foreach ($line in @(& git -C $mainCo worktree list --porcelain 2>$null)) {
        $s = [string]$line
        if ($s.StartsWith('worktree ')) {
            $live[(Get-WorktreeTargetName -RepoRoot $s.Substring('worktree '.Length).Trim())] = $true
        }
    }
    $removed = 0
    foreach ($d in @(Get-ChildItem -LiteralPath $wtRoot -Directory)) {
        if ($live.ContainsKey($d.Name)) {
            [Console]::Out.WriteLine("[prune] keep   $($d.Name) (worktree still exists)")
            continue
        }
        Remove-Item -LiteralPath $d.FullName -Recurse -Force
        [Console]::Out.WriteLine("[prune] removed $($d.Name)")
        $removed++
    }
    [Console]::Out.WriteLine("[prune] removed $removed orphaned worktree target dir(s).")
    exit 0
}

if ($SelfTest) {
    $rc = Invoke-SelfTest
    exit $rc
}

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$script:PrevMuteAudio = $env:GH_MUTE_AUDIO
$env:GH_MUTE_AUDIO = '1'
$simState = @{ Build = $null }
Push-Location -LiteralPath $RepoRoot
try {
    $mergeBase = Get-MergeBase -RepoRoot $RepoRoot -BaseRef $Base
    $changedPaths = @(Get-ChangedFiles -RepoRoot $RepoRoot -MergeBase $mergeBase)
    $selection = Select-CheckPlan -ChangedPaths $changedPaths -Tier $Tier -ExplicitChecks $explicitChecks -WebBench:$WebBench -ProviderLive:$ProviderLive

    $recommendLine = if ($selection.RecommendWebBench) {
        "RECOMMEND: Run with -WebBench (close GenshinHelper first to free port 8765) -- changed: $(Format-MatchReason -MatchedPaths $selection.WebBenchMatches)"
    } else {
        $null
    }

    if ($DryRun) {
        foreach ($item in $selection.Plan) {
            if ($item.Selected) {
                [Console]::Out.WriteLine("$($item.Name): selected ($($item.Reason))")
            } else {
                [Console]::Out.WriteLine("$($item.Name): not selected")
            }
        }
        if ($null -ne $recommendLine) {
            [Console]::Out.WriteLine($recommendLine)
        }
        exit 0
    }

    $envInfo = Resolve-CheckEnvironment -RepoRoot $RepoRoot
    if ($envInfo.ExportedCargoTargetDir) {
        [Console]::Out.WriteLine("[env] Exported CARGO_TARGET_DIR=$($envInfo.CargoTargetDir) (from main checkout .cargo/config.toml)")
    }
    if ($envInfo.ExportedCargoLinker) {
        [Console]::Out.WriteLine("[env] Exported CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=$($envInfo.CargoLinker) (from main checkout .cargo/config.toml)")
    }
    if ($envInfo.WorktreeTargetDir) {
        [Console]::Out.WriteLine("[env] Linked worktree: using its own CARGO_TARGET_DIR=$($envInfo.WorktreeTargetDir) (shared dir would mix build units between worktrees)")
    }

    $executors = Build-RealExecutors `
        -EnvInfo $envInfo `
        -MergeBase $mergeBase `
        -QaOnly $qaOnlyList `
        -QaJobs $qaJobs `
        -QaNoCache:$qaNoCache `
        -AllowBaselineChange:$AllowBaselineChange `
        -SimState $simState

    $notices = if ($null -ne $recommendLine) { @($recommendLine) } else { @() }
    $lowPrio = if ($NormalPriority) { @() } else { $script:LowPriorityChecks }
    $runResult = Invoke-CheckRunner -Plan $selection.Plan -Executors $executors -NoticeLines $notices -LowPriorityChecks $lowPrio -Serial:$Serial

    try {
        $headSha = ((& git -C $RepoRoot rev-parse --short HEAD 2>$null | Select-Object -First 1) -as [string])
        if ([string]::IsNullOrWhiteSpace($headSha)) { $headSha = 'unknown' } else { $headSha = $headSha.Trim() }
        $wtLeaf = Split-Path -Path $RepoRoot -Leaf
        $histRec = New-CheckHistoryRecord `
            -RunResult $runResult `
            -Tier $Tier `
            -ExplicitChecks $explicitChecks `
            -Serial:$Serial `
            -GitSha $headSha `
            -Worktree $wtLeaf
        Write-CheckHistoryEntry -Record $histRec
    } catch [System.IO.IOException], [System.UnauthorizedAccessException], [System.Security.SecurityException], [System.InvalidOperationException] {
        # Safe: history persistence is non-critical telemetry and must not fail the gate.
        [Console]::Error.WriteLine("[history] WARN: could not write check history: $($_.Exception.Message)")
    }

    exit $runResult.ExitCode
} catch {
    [Console]::Error.WriteLine("[check.ps1] ERROR: $($_.Exception.Message)")
    exit 2
} finally {
    if ($null -ne $simState.Build -and $simState.Build.ContainsKey('CopyDir') -and -not [string]::IsNullOrWhiteSpace($simState.Build.CopyDir)) {
        Remove-Item -LiteralPath $simState.Build.CopyDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($null -eq $script:PrevMuteAudio) {
        Remove-Item Env:\GH_MUTE_AUDIO -ErrorAction SilentlyContinue
    } else {
        $env:GH_MUTE_AUDIO = $script:PrevMuteAudio
    }
    Pop-Location
}
