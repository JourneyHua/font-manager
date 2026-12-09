$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
New-Item -ItemType Directory -Path (Join-Path $root '.local') -Force | Out-Null
$scanData = Join-Path $root '.local/scan-data'
$oldData = $env:FONTMANAGER_DATA_DIR
$env:FONTMANAGER_DATA_DIR = $scanData
try {
 $roots = @((Join-Path $env:WINDIR 'Fonts'), (Join-Path $env:LOCALAPPDATA 'Microsoft/Windows/Fonts'))
 foreach ($scanRoot in $roots) {
  if (Test-Path $scanRoot) {
   $files = @(Get-ChildItem -LiteralPath $scanRoot -File -Recurse | Where-Object { $_.Extension -in '.ttf','.otf','.ttc','.otc' })
   [pscustomobject]@{root=$scanRoot; files=$files.Count; bytes=($files | Measure-Object -Property Length -Sum).Sum} | ConvertTo-Json -Compress
  }
 }
 $timer = [Diagnostics.Stopwatch]::StartNew()
 & (Join-Path $root 'target/debug/FontManager.exe') scan | Set-Content -LiteralPath (Join-Path $root '.local/installed-scan.json') -Encoding utf8
 if ($LASTEXITCODE -ne 0) {throw "scan failed: $LASTEXITCODE"}
 $timer.Stop()
 $data = Get-Content -Raw -LiteralPath (Join-Path $root '.local/installed-scan.json') | ConvertFrom-Json
 [pscustomobject]@{seconds=$timer.Elapsed.TotalSeconds; faces=$data.fonts.Count; issues=$data.issues.Count} | ConvertTo-Json
} finally {$env:FONTMANAGER_DATA_DIR=$oldData}
