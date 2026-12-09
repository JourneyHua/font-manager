param(
 [string]$Executable = "$PSScriptRoot/../target/x86_64-pc-windows-msvc/debug/FontManager.exe",
 [string]$OutputDirectory,
 [string[]]$SeedOfficialCacheFrom = @(),
 [string]$SecondarySeedOfficialCacheFrom,
 [ValidateRange(90, 1200)][int]$ProcessTimeoutSeconds = 520
)
$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).Path
if (-not $OutputDirectory) {
 $OutputDirectory = Join-Path "$PSScriptRoot/../.local" ('workflow-native-' + (Get-Date -Format 'yyyyMMdd-HHmmss-fff'))
}
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$OutputDirectory = (Resolve-Path -LiteralPath $OutputDirectory).Path
if (@(Get-ChildItem -LiteralPath $OutputDirectory -Force).Count -gt 0) {
 throw 'Workflow acceptance requires a new empty output directory, including a fresh independent database'
}
$runId = [guid]::NewGuid().ToString('N')
$utf8 = [Text.UTF8Encoding]::new($false)
function Write-Json([string]$Path, $Value) {
 [IO.File]::WriteAllText($Path, ($Value | ConvertTo-Json -Depth 100), $utf8)
}
Add-Type -AssemblyName System.Drawing
if (-not ('WorkflowWindowCapture' -as [type])) {
 Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class WorkflowWindowCapture {
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out RECT rect);
 [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
 [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
}
'@
}
function Get-ThemePixels($Bitmap, [double]$Scale, [bool]$Dark) {
 $expected = if ($Dark) { @(29,32,38) } else { @(255,255,255) }
 $matches = 0; $samples = 0
 $top = [int][Math]::Round(8*$Scale)
 $bottom = [int][Math]::Round(28*$Scale)
 for ($y=$top; $y -lt $bottom; $y+=2) {
  for ($x=[int]($Bitmap.Width*0.35); $x -lt [int]($Bitmap.Width*0.65); $x+=3) {
   $pixel = $Bitmap.GetPixel($x,$y)
   $distance = [Math]::Abs($pixel.R-$expected[0])+[Math]::Abs($pixel.G-$expected[1])+[Math]::Abs($pixel.B-$expected[2])
   if ($distance -le 24) { $matches++ }
   $samples++
  }
 }
 $controls = @()
 # Production chrome has three 46-DIP controls and 16-DIP SVG masks.
 foreach ($fromRight in @(115,69,23)) {
  $centerX = $Bitmap.Width-[int][Math]::Round($fromRight*$Scale)
  $centerY = [int][Math]::Round(18*$Scale)
  $radius = [int][Math]::Ceiling(10*$Scale)
  $ink = 0
  for ($y=[Math]::Max(0,$centerY-$radius); $y -lt [Math]::Min($Bitmap.Height,$centerY+$radius); $y++) {
   for ($x=[Math]::Max(0,$centerX-$radius); $x -lt [Math]::Min($Bitmap.Width,$centerX+$radius); $x++) {
    $pixel = $Bitmap.GetPixel($x,$y)
    $distance = [Math]::Abs($pixel.R-$expected[0])+[Math]::Abs($pixel.G-$expected[1])+[Math]::Abs($pixel.B-$expected[2])
    if ($distance -gt 140) { $ink++ }
   }
  }
  $controls += [ordered]@{ from_right_dip=$fromRight; ink_pixels=$ink; passed=($ink -ge 3) }
 }
 $fraction = if ($samples -gt 0) { $matches/$samples } else { 0 }
 [ordered]@{
  dark=$Dark; scale=$Scale; titlebar_panel_match=$fraction
  vector_controls=$controls
  passed=($fraction -ge 0.85 -and @($controls | Where-Object { -not $_.passed }).Count -eq 0)
 }
}
function Save-WindowCapture([IntPtr]$WindowHandle, [string]$Destination, [string]$Stage) {
 $rect = New-Object WorkflowWindowCapture+RECT
 if (-not [WorkflowWindowCapture]::GetWindowRect($WindowHandle,[ref]$rect)) { throw 'Cannot read native window bounds' }
 $width=$rect.Right-$rect.Left; $height=$rect.Bottom-$rect.Top
 if ($width -lt 200 -or $height -lt 200) { throw 'Unexpected native window dimensions' }
 $bitmap = New-Object System.Drawing.Bitmap($width,$height)
 $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
 try {
  $dc=$graphics.GetHdc()
  try { if (-not [WorkflowWindowCapture]::PrintWindow($WindowHandle,$dc,2)) { throw 'Native PrintWindow capture failed' } }
  finally { $graphics.ReleaseHdc($dc) }
  $colors=[Collections.Generic.HashSet[int]]::new()
  for ($y=0; $y -lt $height; $y+=[Math]::Max(1,[int]($height/35))) {
   for ($x=0; $x -lt $width; $x+=[Math]::Max(1,[int]($width/35))) { [void]$colors.Add($bitmap.GetPixel($x,$y).ToArgb()) }
  }
  if ($colors.Count -lt 5) { throw 'Native screenshot has no visible UI content' }
  $bitmap.Save($Destination,[System.Drawing.Imaging.ImageFormat]::Png)
  $theme=$null
  if ($Stage -eq 'themelight' -or $Stage -eq 'themedark') {
   $dpi=[WorkflowWindowCapture]::GetDpiForWindow($WindowHandle)
   if ($dpi -eq 0) { throw 'Native window DPI is unavailable' }
   $theme=Get-ThemePixels $bitmap ($dpi/96.0) ($Stage -eq 'themedark')
  }
  [ordered]@{ file_path=$Destination; width=$width; height=$height; sampled_colors=$colors.Count; nonblank=$true; theme_pixels=$theme }
 } finally { $graphics.Dispose(); $bitmap.Dispose() }
}
function Seed-OfficialCache([string]$Source,[string]$Destination) {
 $sourceRoot=(Resolve-Path -LiteralPath $Source).Path.TrimEnd([IO.Path]::DirectorySeparatorChar)
 $destinationRoot=[IO.Path]::GetFullPath($Destination)
 if ($sourceRoot -eq $destinationRoot) { throw 'Seed source must differ from the independent destination' }
 if (((Get-Item -LiteralPath $sourceRoot).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or @(Get-ChildItem -LiteralPath $sourceRoot -Recurse -Attributes ReparsePoint).Count -gt 0) {
  throw 'Official seed must contain ordinary files and directories only'
 }
 $transactions=@{}
 foreach ($manifest in @(Get-ChildItem -LiteralPath $sourceRoot -Recurse -File -Filter '*.fontmanager-evidence.json')) {
  $relative=$manifest.FullName.Substring($sourceRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
  $parts=$relative -split '[\\/]'
  if ($parts.Count -ge 4 -and $parts[1] -match '^[0-9a-f]{40}-' -and $parts[2] -eq 'fonts') {
   $transactions[(Join-Path $parts[0] $parts[1])]=$true
  }
 }
 foreach ($transaction in $transactions.Keys) {
  foreach ($file in @(Get-ChildItem -LiteralPath (Join-Path $sourceRoot $transaction) -Recurse -File)) {
   $relative=$file.FullName.Substring($sourceRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
   $target=Join-Path $destinationRoot $relative
   New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
   Copy-Item -LiteralPath $file.FullName -Destination $target -Force
  }
 }
 # Relocate path fields only. Sources subsequently validates actual hashes,
 # original pinned revision, source URL, font bytes and full license bytes.
 foreach ($manifest in @(Get-ChildItem -LiteralPath $destinationRoot -Recurse -File -Filter '*.fontmanager-evidence.json')) {
  $saved=Get-Content -LiteralPath $manifest.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
  if ($saved.schema_version -ne 1) { throw 'Unsupported official cache manifest schema' }
  $relative=$manifest.FullName.Substring($destinationRoot.Length).TrimStart([IO.Path]::DirectorySeparatorChar)
  $parts=$relative -split '[\\/]'
  if ($parts.Count -lt 4 -or $parts[2] -ne 'fonts') { throw 'Seed manifest is outside a completed font transaction' }
  $transaction=Join-Path (Join-Path $destinationRoot $parts[0]) $parts[1]
  $fontPath=$manifest.FullName.Substring(0,$manifest.FullName.Length-'.fontmanager-evidence.json'.Length)
  $saved.evidence.file_path='\\?\'+[IO.Path]::GetFullPath($fontPath)
  foreach ($document in $saved.license_documents) { $document.file_path='\\?\'+[IO.Path]::GetFullPath((Join-Path (Join-Path $transaction 'licenses') $document.path)) }
  Write-Json $manifest.FullName $saved
 }
}
function Get-ReadonlyState {
 $files=@()
 foreach ($root in @((Join-Path $env:WINDIR 'Fonts'),(Join-Path $env:LOCALAPPDATA 'Microsoft/Windows/Fonts'))) {
  if (Test-Path -LiteralPath $root) {
   foreach ($file in @(Get-ChildItem -LiteralPath $root -Recurse -File | Sort-Object FullName)) {
    $files += [ordered]@{ path=$file.FullName; bytes=$file.Length; write_ticks=$file.LastWriteTimeUtc.Ticks }
   }
  }
 }
 $registry=@()
 foreach ($hive in @([Microsoft.Win32.RegistryHive]::CurrentUser,[Microsoft.Win32.RegistryHive]::LocalMachine)) {
  $base=[Microsoft.Win32.RegistryKey]::OpenBaseKey($hive,[Microsoft.Win32.RegistryView]::Default)
  try {
   $key=$base.OpenSubKey('SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts',$false)
   if ($key) {
    try {
     foreach ($name in @($key.GetValueNames() | Sort-Object)) {
      $registry += [ordered]@{ hive=$hive.ToString(); name=$name; kind=$key.GetValueKind($name).ToString(); value=$key.GetValue($name,$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) }
     }
    } finally { $key.Dispose() }
   }
  } finally { $base.Dispose() }
 }
 $dailyDatabase=Join-Path $env:LOCALAPPDATA 'FontManager/library.sqlite3'
 $daily=$null
 if (Test-Path -LiteralPath $dailyDatabase) {
  $item=Get-Item -LiteralPath $dailyDatabase
  $daily=[ordered]@{ path=$dailyDatabase; bytes=$item.Length; write_ticks=$item.LastWriteTimeUtc.Ticks; sha256=(Get-FileHash -LiteralPath $dailyDatabase -Algorithm SHA256).Hash }
 }
 $serialized=([ordered]@{ files=$files; registry=$registry; daily_database=$daily } | ConvertTo-Json -Depth 20 -Compress)
 $hash=[Security.Cryptography.SHA256]::Create()
 try { $digest=[BitConverter]::ToString($hash.ComputeHash($utf8.GetBytes($serialized))).Replace('-','').ToLowerInvariant() }
 finally { $hash.Dispose() }
 [ordered]@{ sha256=$digest; font_files=$files.Count; registry_entries=$registry.Count; daily_database=$daily }
}
$previousData=$env:FONTMANAGER_DATA_DIR
$previousRun=$env:FONTMANAGER_WORKFLOW_RUN_ID
$env:FONTMANAGER_DATA_DIR=Join-Path $OutputDirectory 'data'
$env:FONTMANAGER_WORKFLOW_RUN_ID=$runId
$process=$null
$runStarted=[DateTime]::UtcNow
$captures=@()
$validation=[ordered]@{ mode='independent-workflow'; run_id=$runId; passed=$false; output_directory=$OutputDirectory }
try {
 New-Item -ItemType Directory -Path $env:FONTMANAGER_DATA_DIR -Force | Out-Null
 if ($SecondarySeedOfficialCacheFrom) { $SeedOfficialCacheFrom += $SecondarySeedOfficialCacheFrom }
 foreach ($source in $SeedOfficialCacheFrom) { Seed-OfficialCache $source (Join-Path $env:FONTMANAGER_DATA_DIR 'downloads') }
 $before=Get-ReadonlyState
 Write-Json (Join-Path $OutputDirectory 'readonly-before.json') $before
 $resultPath=Join-Path $OutputDirectory 'result.json'
 $stagePath=Join-Path $OutputDirectory 'result.stage.json'
 $capturePath=Join-Path $OutputDirectory 'result.capture.json'
 Write-Json (Join-Path $OutputDirectory 'run-metadata.json') ([ordered]@{
  mode='independent-workflow'; run_id=$runId; started_utc=$runStarted.ToString('o')
  executable=$Executable; executable_sha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash.ToLowerInvariant()
  data_directory=$env:FONTMANAGER_DATA_DIR; seed_sources=$SeedOfficialCacheFrom
  native_operations_permitted=$false; batch_execution='memory-only'
 })
 $arguments=@('--smoke',('"'+$resultPath+'"'),'--smoke-independent','--smoke-workflow')
 $process=Start-Process -FilePath $Executable -ArgumentList $arguments -PassThru -RedirectStandardOutput (Join-Path $OutputDirectory 'stdout.log') -RedirectStandardError (Join-Path $OutputDirectory 'stderr.log')
 # Retain the handle so ExitCode remains available after a short-lived process.
 $nativeProcessHandle=$process.Handle
 $deadline=[DateTime]::UtcNow.AddSeconds(15)
 do {
  Start-Sleep -Milliseconds 150
  $process.Refresh()
  if ($process.HasExited) { throw "FontManager exited before creating a native window: $($process.ExitCode)" }
  $handle=$process.MainWindowHandle
 } while ($handle -eq [IntPtr]::Zero -and [DateTime]::UtcNow -lt $deadline)
 if ($handle -eq [IntPtr]::Zero) { throw 'No native FontManager window appeared' }
 $iconValidation=& "$PSScriptRoot/check-app-icon.ps1" -Executable $Executable -WindowHandle $handle -OutputDirectory $OutputDirectory
 if (-not $iconValidation.passed -or -not $iconValidation.native_window.matched) { throw 'Selected executable/native window icon failed verification' }
 $validation['application_icon']=$iconValidation
 $seen=@{}
 $deadline=[DateTime]::UtcNow.AddSeconds($ProcessTimeoutSeconds)
 while (-not $process.WaitForExit(120)) {
  if ([DateTime]::UtcNow -ge $deadline) { throw "Native workflow exceeded $ProcessTimeoutSeconds seconds" }
  if (-not (Test-Path -LiteralPath $stagePath)) { continue }
  try { $stage=Get-Content -LiteralPath $stagePath -Raw -Encoding UTF8 | ConvertFrom-Json } catch { continue }
  if ($stage.run_id -ne $runId -or -not $stage.ready -or $stage.stage -notmatch '^[a-z]+$' -or $stage.stage_number -lt 1 -or $seen.ContainsKey($stage.stage_number)) { continue }
  # The app holds this exact stage until the following capture receipt arrives.
  Start-Sleep -Milliseconds 500
  if ($process.HasExited) { break }
  $destination=Join-Path $OutputDirectory ($stage.stage+'.png')
  $capture=Save-WindowCapture $handle $destination $stage.stage
  $capture['run_id']=$runId; $capture['stage']=$stage.stage; $capture['stage_number']=$stage.stage_number
  $capture['sha256']=(Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash.ToLowerInvariant()
  $capture['captured_utc']=[DateTime]::UtcNow.ToString('o')
  $captures += $capture
  Write-Json (Join-Path $OutputDirectory 'captures.json') $captures
  Write-Json $capturePath $capture
  $seen[$stage.stage_number]=$true
 }
 if ($process.ExitCode -ne 0) { throw "FontManager workflow exit code: $($process.ExitCode)" }
 if (-not (Test-Path -LiteralPath $resultPath) -or (Get-Item -LiteralPath $resultPath).LastWriteTimeUtc -lt $runStarted) { throw 'Fresh native workflow result is missing' }
 $result=Get-Content -LiteralPath $resultPath -Raw -Encoding UTF8 | ConvertFrom-Json
 $after=Get-ReadonlyState
 Write-Json (Join-Path $OutputDirectory 'readonly-after.json') $after
 $unchanged=$before.sha256 -eq $after.sha256
 $validation['installed_fonts_registry_and_daily_database_unchanged']=$unchanged
 if (-not $unchanged) { throw 'Installed font metadata, font registry or daily database changed during acceptance; inspect read-only snapshots' }
 if ($result.mode -ne 'independent-workflow' -or $result.run_id -ne $runId -or -not $result.workflow_finished -or -not $result.scan_complete -or -not $result.window_rendered -or $result.fonts -lt 1) { throw 'Native scan, window rendering or workflow did not complete' }
 $requiredChecks=@(
  'independent_data_and_mutation_guard','real_scan_and_validated_official_seed',
  'family_collapsed_and_local_selected','family_expansion_renders_styles',
  'local_to_discover_preserves_shared_selection','discover_to_local_preserves_shared_selection',
  'exact_installed_catalog_hides_install','exact_installed_local_copy_hides_install',
  'simplified_region_is_separate_from_glyph_coverage','taiwan_region_is_separate_from_glyph_coverage',
  'hongkong_region_is_separate_from_glyph_coverage','pancjk_region_is_separate_from_glyph_coverage',
  'batch_combines_both_page_selections','real_blocked_merged_batch_confirmation_rendered',
  'real_installed_inventory_failure_blocks_every_item','memory_ready_merged_batch_confirmation_rendered',
  'memory_ready_confirmation_cancel_changes_no_fonts','complete_collection_faces_visible_in_plan','batch_confirmation_cancel_changes_no_fonts',
  'memory_batch_cancel_retains_completed_results','light_theme_rendered_in_native_chrome',
  'dark_theme_rendered_in_native_chrome','target_font_files_unchanged','no_native_mutation_attempt'
 )
 $requiredStages=@('localselected','familyexpanded','discoverselected','localreturn','catalogexact','localexact','regionsimplified','regiontaiwan','regionhongkong','regionpancjk','batchprepare','batchconfirm','batchcancelled','batchmemoryready','batchmemorycancelled','batchresultsfixture','themelight','themedark','workflowfinal')
 $failures=@($result.checks | Where-Object { -not $_.passed } | Select-Object -ExpandProperty name)
 $validation['failed_native_checks']=$failures
 if (-not $result.passed -or $failures.Count -gt 0) { throw ('Native workflow checks failed: '+($failures -join ', ')) }
 foreach ($name in $requiredChecks) {
  if (@($result.checks | Where-Object { $_.name -eq $name -and $_.passed }).Count -ne 1) { throw "Native workflow omitted or duplicated check $name" }
 }
 foreach ($name in $requiredStages) {
  $captured=@($captures | Where-Object { $_.stage -eq $name -and $_.run_id -eq $runId -and $_.nonblank })
  if ($captured.Count -ne 1 -or -not (Test-Path -LiteralPath $captured[0].file_path)) { throw "Fresh native screenshot is missing for $name" }
 }
 $themeCaptures=@($captures | Where-Object { $_.stage -eq 'themelight' -or $_.stage -eq 'themedark' })
 $validation['theme_pixels']=@($themeCaptures | ForEach-Object { [ordered]@{ stage=$_.stage; pixels=$_.theme_pixels } })
 if ($themeCaptures.Count -ne 2 -or @($themeCaptures | Where-Object { -not $_.theme_pixels.passed }).Count -gt 0) { throw 'Light/dark titlebar colors or vector control pixels failed native screenshot verification' }
 if ($themeCaptures[0].sha256 -eq $themeCaptures[1].sha256) { throw 'Theme screenshots are identical' }
 if ($result.native_mutation_attempted -or $result.memory_execution.native_operations -ne 0 -or -not $result.memory_execution.fixture_only) { throw 'Workflow attempted a real mutation or did not mark memory-only execution' }
 if (@($result.memory_execution.report.results).Count -ne 4) { throw 'Memory-only report lacks four actual executor item results' }
 $realItems=@($result.real_confirmation_plan.items)
 if ($realItems.Count -lt 2 -or @($realItems | Where-Object { $_.disposition -ne 'Blocked' }).Count -gt 0) { throw 'Real machine plan was not conservatively blocked by its unreadable inventory' }
 foreach ($item in $realItems) {
  if (@($item.reasons | Where-Object { $_ -match 'mstmc[.]ttf' }).Count -lt 1) { throw 'Real blocked item omitted the actual unreadable installed-file reason' }
 }
 $memoryPlan=$result.memory_confirmation_plan
 if (-not $memoryPlan.fixture_only -or $memoryPlan.backend -ne 'MemoryBatchBackend' -or $memoryPlan.native_operations -ne 0 -or $memoryPlan.memory_operation_calls -ne 0 -or $memoryPlan.ready_count -lt 3 -or @($memoryPlan.plan.items | Where-Object { $_.disposition -ne 'Ready' }).Count -gt 0) { throw 'Independent memory confirmation lacks three genuinely prepared Ready items or attempted execution' }
 $realExecute=@($result.renders | Where-Object { $_.stage_number -eq 12 -and $_.kind -eq 'batch_execute_control' })
 $memoryExecute=@($result.renders | Where-Object { $_.stage_number -eq 14 -and $_.kind -eq 'batch_execute_control' -and $_.payload.fixture_only -and $_.payload.ready_count -ge 3 })
 if ($realExecute.Count -ne 0 -or $memoryExecute.Count -lt 1) { throw 'Actual execute control visibility does not match blocked real and Ready memory plans' }
 $validation['real_machine_execution']='blocked: unreadable mstmc.ttf prevents a complete installed inventory'
 $validation['memory_confirmation_ready']=$memoryPlan.ready_count
 $validation['memory_confirmation_fixture_only']=$true
 $validation['passed']=$true
 $validation['result']=$resultPath
 $validation['fonts']=$result.fonts
 $validation['captures']=$captures.Count
 $validation['native_checks']=@($result.checks).Count
 $validation['elapsed_seconds']=$result.elapsed_seconds
} catch {
 $validation['error']=$_.Exception.Message
 throw
} finally {
 $env:FONTMANAGER_DATA_DIR=$previousData
 $env:FONTMANAGER_WORKFLOW_RUN_ID=$previousRun
 if ($process -and -not $process.HasExited) { Stop-Process -Id $process.Id; $process.WaitForExit() }
 Write-Json (Join-Path $OutputDirectory 'validation.json') $validation
}
$validation | ConvertTo-Json -Depth 20
