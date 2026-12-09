param(
 [string]$Executable = "$PSScriptRoot/../target/x86_64-pc-windows-msvc/debug/FontManager.exe",
 [string]$OutputDirectory,
 [switch]$Tour,
 [switch]$Independent,
 [string]$SeedOfficialCacheFrom,
 [ValidateRange(60, 1800)][int]$ProcessTimeoutSeconds = 620
)
$ErrorActionPreference = 'Stop'
if ($Independent) { $Tour = $true }
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
 $runId = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
 $OutputDirectory = Join-Path $PSScriptRoot ("../.local/ui-smoke/$runId")
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$Executable = (Resolve-Path $Executable).Path
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$OutputDirectory = (Resolve-Path $OutputDirectory).Path
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class FontWindowCapture {
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out RECT rect);
 [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr deviceContext, uint flags);
}
'@
function Save-WindowCapture([IntPtr]$WindowHandle, [string]$Destination) {
 $rect = New-Object FontWindowCapture+RECT
 if (-not [FontWindowCapture]::GetWindowRect($WindowHandle, [ref]$rect)) { throw 'Could not read the FontManager window bounds' }
 $width = $rect.Right - $rect.Left
 $height = $rect.Bottom - $rect.Top
 if ($width -lt 100 -or $height -lt 100) { throw 'Unexpected FontManager window dimensions' }
 $bitmap = New-Object System.Drawing.Bitmap($width, $height)
 $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
 try {
  $deviceContext = $graphics.GetHdc()
  try {
   if (-not [FontWindowCapture]::PrintWindow($WindowHandle, $deviceContext, 2)) { throw 'Direct FontManager window capture failed' }
  } finally { $graphics.ReleaseHdc($deviceContext) }
  $colors = [System.Collections.Generic.HashSet[int]]::new()
  $stepX = [Math]::Max(1, [int]($width / 30))
  $stepY = [Math]::Max(1, [int]($height / 30))
  for ($y = 0; $y -lt $height; $y += $stepY) {
   for ($x = 0; $x -lt $width; $x += $stepX) { [void]$colors.Add($bitmap.GetPixel($x, $y).ToArgb()) }
  }
  if ($colors.Count -lt 3) { throw 'Native window capture contains no visible UI content' }
  $bitmap.Save($Destination, [System.Drawing.Imaging.ImageFormat]::Png)
 } finally { $graphics.Dispose(); $bitmap.Dispose() }
}
function Seed-OfficialCache([string]$Source, [string]$Destination) {
 $sourceRoot = (Resolve-Path $Source).Path.TrimEnd([IO.Path]::DirectorySeparatorChar)
 $destinationRoot = [IO.Path]::GetFullPath($Destination)
 if ($sourceRoot -eq $destinationRoot) { throw 'Official cache source must differ from the isolated destination' }
 if (@(Get-ChildItem -LiteralPath $sourceRoot -Recurse -Attributes ReparsePoint).Count -gt 0) { throw 'Official cache seed must contain ordinary files and directories' }
 $transactions = @{}
 foreach ($manifest in @(Get-ChildItem -LiteralPath $sourceRoot -Recurse -File -Filter '*.fontmanager-evidence.json')) {
  $relative = $manifest.FullName.Substring($sourceRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
  $parts = $relative -split '[\\/]'
  if ($parts.Count -ge 4 -and $parts[1] -match '^[0-9a-f]{40}-' -and $parts[2] -eq 'fonts') {
   $transaction = Join-Path $parts[0] $parts[1]
   $transactions[$transaction] = $true
  }
 }
 foreach ($transaction in $transactions.Keys) {
  foreach ($file in @(Get-ChildItem -LiteralPath (Join-Path $sourceRoot $transaction) -Recurse -File)) {
   $relative = $file.FullName.Substring($sourceRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
   $target = Join-Path $destinationRoot $relative
   New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
   Copy-Item -LiteralPath $file.FullName -Destination $target -Force
  }
 }
 foreach ($manifest in @(Get-ChildItem -LiteralPath $destinationRoot -Recurse -File -Filter '*.fontmanager-evidence.json')) {
  $saved = Get-Content -LiteralPath $manifest.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
  if ($saved.schema_version -ne 1) { throw 'Unsupported official cache manifest' }
  $relative = $manifest.FullName.Substring($destinationRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
  $parts = $relative -split '[\\/]'
  if ($parts.Count -lt 4 -or $parts[2] -ne 'fonts') { throw 'Official cache manifest is outside a completed font transaction' }
  $transaction = Join-Path (Join-Path $destinationRoot $parts[0]) $parts[1]
  $fontPath = $manifest.FullName.Substring(0, $manifest.FullName.Length - '.fontmanager-evidence.json'.Length)
  # Relocate paths only. Sources rechecks the untouched font/license bytes and provenance.
  $saved.evidence.file_path = '\\?\' + [IO.Path]::GetFullPath($fontPath)
  foreach ($document in $saved.license_documents) {
   $document.file_path = '\\?\' + [IO.Path]::GetFullPath((Join-Path (Join-Path $transaction 'licenses') $document.path))
  }
  [IO.File]::WriteAllText($manifest.FullName, ($saved | ConvertTo-Json -Depth 15), [Text.UTF8Encoding]::new($false))
 }
}
$previousData = $env:FONTMANAGER_DATA_DIR
$env:FONTMANAGER_DATA_DIR = Join-Path $OutputDirectory 'data'
$process = $null
try {
 if ($SeedOfficialCacheFrom) { Seed-OfficialCache $SeedOfficialCacheFrom (Join-Path $env:FONTMANAGER_DATA_DIR 'downloads') }
 $resultPath = Join-Path $OutputDirectory 'result.json'
 $arguments = @('--smoke', ('"' + $resultPath + '"'))
 if ($Tour) { $arguments += '--smoke-tour' }
 if ($Independent) { $arguments += '--smoke-independent' }
 $runStarted = [DateTime]::UtcNow
 [ordered]@{
  mode = $(if ($Independent) { 'independent' } else { 'full' })
  started_utc = $runStarted.ToString('o')
  executable_sha256 = (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash.ToLowerInvariant()
  executable = $Executable
 } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $OutputDirectory 'run-metadata.json') -Encoding UTF8
 $process = Start-Process -FilePath $Executable -ArgumentList $arguments -PassThru -RedirectStandardOutput (Join-Path $OutputDirectory 'stdout.log') -RedirectStandardError (Join-Path $OutputDirectory 'stderr.log')
 $nativeProcessHandle = $process.Handle
 $deadline = [DateTime]::UtcNow.AddSeconds(12)
 do {
  Start-Sleep -Milliseconds 200
  $process.Refresh()
  if ($process.HasExited) { throw "FontManager exited before creating a window: $($process.ExitCode)" }
  $handle = $process.MainWindowHandle
 } while ($handle -eq [IntPtr]::Zero -and [DateTime]::UtcNow -lt $deadline)
 if ($handle -eq [IntPtr]::Zero) { throw 'No native FontManager window appeared within 12 seconds' }
 Start-Sleep -Seconds 8
 Save-WindowCapture $handle (Join-Path $OutputDirectory 'window.png')
 $seenStages = @{}
 $stagePath = Join-Path $OutputDirectory 'result.stage.json'
 $deadline = [DateTime]::UtcNow.AddSeconds($ProcessTimeoutSeconds)
 while (-not $process.WaitForExit(200)) {
  if ([DateTime]::UtcNow -ge $deadline) { throw "FontManager smoke mode did not close cleanly within $ProcessTimeoutSeconds seconds" }
  if ($Tour -and (Test-Path $stagePath) -and (Get-Item $stagePath).LastWriteTimeUtc -ge $runStarted) {
   try { $stage = (Get-Content -Raw -Encoding UTF8 $stagePath | ConvertFrom-Json).stage } catch { continue }
   if ($stage -match '^[a-z]+$' -and -not $seenStages.ContainsKey($stage)) {
    $seenStages[$stage] = $true
    Start-Sleep -Milliseconds 350
    if ($process.HasExited) { break }
    Save-WindowCapture $handle (Join-Path $OutputDirectory ($stage+'.png'))
   }
  }
 }
 if ($process.ExitCode -ne 0) { throw "FontManager exit code: $($process.ExitCode)" }
 if (-not (Test-Path $resultPath)) { throw 'FontManager did not create the smoke result' }
 if ((Get-Item $resultPath).LastWriteTimeUtc -lt $runStarted) { throw 'FontManager smoke result is stale from an earlier run' }
 $result = Get-Content -Raw -Encoding UTF8 $resultPath | ConvertFrom-Json
 if ($result.fonts -lt 1 -or $result.previews -lt 1 -or -not $result.scan_complete -or -not $result.window_rendered) { throw 'FontManager did not complete real font scanning and exact-file preview' }
 if ($Tour) {
  if (-not $result.tour_finished -or $result.max_previews -lt 4) { throw 'Native UI tour did not finish with four font rasters' }
  $requiredPages = @('local','discover','favorites','group','compare','history','settings','license')
  foreach ($page in $requiredPages) {
   if ($result.pages_rendered -notcontains $page) { throw "Native UI tour omitted page $page" }
  }
  $requiredChecks = @('favorite_persisted','group_persisted','scan_auto_audit','local_list_glyphs','local_detail_glyphs','discover_list_glyphs','discover_detail_glyphs','shared_sample_discover','missing_glyph_discover','shared_size_discover','shared_sample_local','shared_size_local','missing_glyph_local','favorite_filter','group_filter','four_font_comparison','local_catalog_no_refresh','font_search','verified_filter_excludes_inferred')
  foreach ($check in $requiredChecks) {
   $entries = @($result.tour_checks | Where-Object { $_[0] -eq $check })
   if ($entries.Count -ne 1) { throw "Native UI tour omitted or duplicated check $check" }
   if ($Independent -and $check -eq 'scan_auto_audit') {
    if ($entries[0][1] -ne (-not $result.audit.cancelled)) { throw 'Legacy full-audit check disagrees with actual cancellation' }
   } elseif ($entries[0][1] -ne $true) { throw "Native UI tour failed check $check" }
  }
  $failedChecks = @($result.tour_checks | Where-Object { -not $_[1] })
  if ($Independent) {
   if (-not $result.audit -or -not $result.audit.cancelled -or $result.audit.offline -or @($result.audit.fonts).Count -ge $result.fonts -or $failedChecks.Count -ne 1 -or $failedChecks[0][0] -ne 'scan_auto_audit') { throw 'Independent UI acceptance must retain the actual cancelled partial audit and its failed legacy check' }
  } elseif ($failedChecks.Count -gt 0) { throw 'Native UI tour contains failed checks' }
  $renders = @($result.preview_renders | Where-Object { $_.width -gt 0 -and $_.height -gt 0 -and $_.ink_pixels -gt 0 -and $_.key -match '^[0-9a-f]{64}:\d+:' })
  $sharedSample = '字集 Font Aa 4567 ' + [char]::ConvertFromUtf32(0x10ffff)
  foreach ($page in @('local','discover')) {
   foreach ($surface in @('list','detail')) {
    $images = @($renders | Where-Object { $_.page -eq $page -and $_.surface -eq $surface })
    if ($images.Count -lt 1) { throw "No visible exact-font image recorded for $page/$surface" }
    if (@($images | Where-Object { $_.key.Contains(':' + $sharedSample + ':72:') -and $_.missing -gt 0 }).Count -lt 1) { throw "Shared sample, size and missing-glyph evidence absent for $page/$surface" }
   }
  }
  $compareKeys = @($renders | Where-Object { $_.page -eq 'compare' -and $_.surface -eq 'detail' } | Select-Object -ExpandProperty key -Unique)
  if ($compareKeys.Count -lt 4) { throw 'Four distinct real font images were not inserted into comparison cards' }
  if (-not $Independent) {
   if (-not $result.audit -or $result.audit.cancelled -or $result.audit.offline -or @($result.audit.fonts).Count -ne $result.fonts -or ($result.audit.checked + $result.audit.reused) -lt 1) { throw 'Automatic scan audit did not return a complete per-font report' }
   if (@($result.audit_results.PSObject.Properties).Count -ne $result.fonts) { throw 'Audit report was not applied to every scanned font' }
  } elseif (@($result.audit_results.PSObject.Properties).Count -ne @($result.audit.fonts).Count) { throw 'Cancelled audit did not retain exactly its returned rows' }
  if (Test-Path (Join-Path $env:FONTMANAGER_DATA_DIR 'catalog-cache.json')) { throw 'UI smoke unexpectedly wrote a refreshed remote catalog' }
  foreach ($stage in @('local','discover','discovertext','discoversize','localshared','favorites','group','compare','history','settings','license','search','verified')) {
   $capturePath = Join-Path $OutputDirectory ($stage + '.png')
   if (-not (Test-Path $capturePath) -or (Get-Item $capturePath).LastWriteTimeUtc -lt $runStarted) { throw "Fresh native screenshot is missing for stage $stage" }
  }
 }
 if ($Independent) {
   $requiredUiChecks = @(
    'independent_keeps_legacy_audit_truth', 'coverage_sample_invalidates', 'coverage_untested_is_separate',
    'coverage_complete_from_real_glyphs', 'coverage_completed_selection_notice_rendered', 'coverage_complete_rendered_count',
    'coverage_survives_bitmap_eviction_and_navigation', 'coverage_old_sample_does_not_leak',
    'coverage_missing_chinese_and_other_overlap', 'coverage_chinese_rendered_count', 'coverage_other_rendered_count',
    'coverage_combines_search_license_favorites', 'coverage_combines_search_license_group',
    'coverage_missing_english_from_real_glyphs', 'coverage_english_rendered_count',
    'coverage_invalid_fixture_is_isolated', 'coverage_error_is_not_missing_or_complete', 'coverage_error_rendered_count',
    'coverage_catalog_combines_search_and_license', 'coverage_filter_never_downloads_catalog_implicitly',
    'coverage_catalog_explicit_test_uses_real_file', 'uninstall_backup_defaults_on', 'uninstall_no_backup_warning_rendered',
    'uninstall_backup_resets_next_operation', 'replacement_preparation_does_not_interrupt', 'replacement_plan_uses_real_official_candidate',
    'replacement_confirmation_renders_versions_scope_and_faces', 'history_no_backup_has_no_restore_action',
    'confirmation_tour_does_not_modify_fonts', 'independent_tour_finished_with_real_preview'
   )
   if (@($result.ui_checks).Count -ne $requiredUiChecks.Count) { throw 'Independent UI check count is incomplete or contains unexpected entries' }
   foreach ($check in $requiredUiChecks) {
    $entries = @($result.ui_checks | Where-Object { $_[0] -eq $check })
    if ($entries.Count -ne 1 -or $entries[0][1] -ne $true) { throw "Independent UI acceptance failed or omitted check $check" }
   }
   foreach ($stage in @('coverageuntested','coverageexplicit','coveragecomplete','coveragecached','coveragechanged','coveragechinesepending','coveragechinese','coverageother','coveragefavorites','coveragegroup','coverageenglishpending','coverageenglish','coverageerrorpending','coverageerror','coveragecatalog','coveragecataloguntested','coveragecatalogexplicit','uninstallbackup','uninstallnobackup','uninstallreset','replacementprepare','replacementconfirm','historynobackup','coveragefinal')) {
    $capturePath = Join-Path $OutputDirectory ($stage + '.png')
    if (-not (Test-Path $capturePath) -or (Get-Item $capturePath).LastWriteTimeUtc -lt $runStarted) { throw "Fresh independent screenshot is missing for stage $stage" }
   }
   if (@($result.ui_renders | Where-Object { $_.kind -eq 'mutation_attempt' }).Count -gt 0) { throw 'Independent UI tour attempted a real font operation' }
  }
  [ordered]@{
   result = $resultPath; mode = $(if ($Independent) { 'independent' } else { 'full' })
   fonts = $result.fonts; pages = @($result.pages_rendered).Count
   tour_finished = $result.tour_finished; legacy_checks = @($result.tour_checks).Count
   ui_checks = @($result.ui_checks).Count; preview_images = @($result.preview_renders).Count
   audit_cancelled = $result.audit.cancelled; audit_returned = @($result.audit.fonts).Count
   elapsed_seconds = $result.elapsed_seconds
  } | ConvertTo-Json -Depth 5
} finally {
 $env:FONTMANAGER_DATA_DIR = $previousData
 if ($process -and -not $process.HasExited) { Stop-Process -Id $process.Id }
}
