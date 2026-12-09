#requires -Version 7.0
param([string]$Executable = "$PSScriptRoot/../target/debug/FontManager.exe")
$ErrorActionPreference = "Stop"
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$root = Join-Path $PSScriptRoot ("../.local/helper-log-safety/"+[guid]::NewGuid().ToString("N"))
$data = Join-Path $root "data"
[IO.Directory]::CreateDirectory($data) | Out-Null
$target = [IO.Path]::GetFullPath((Join-Path $root "private-fixture.txt"))
$bytes = [Text.Encoding]::UTF8.GetBytes("FontManager private helper safety fixture. Preserve these exact bytes.")
[IO.File]::WriteAllBytes($target,$bytes)
foreach ($name in @("startup-error.log","crash.log")) { New-Item -ItemType HardLink -Path (Join-Path $data $name) -Target $target | Out-Null }
$before = [Convert]::ToHexString($bytes)
$previous = $env:FONTMANAGER_DATA_DIR
$env:FONTMANAGER_DATA_DIR = [IO.Path]::GetFullPath($data)
$process = $null
try {
    # No RunAs, UAC or font mutation: the internal helper must reject this request.
    $request = [IO.Path]::GetFullPath((Join-Path $root "invalid-request.json"))
    $process=Start-Process -FilePath $Executable -ArgumentList @("--font-operation",('"'+$request+'"')) -PassThru -RedirectStandardError (Join-Path $root "stderr.txt") -RedirectStandardOutput (Join-Path $root "stdout.txt")
    $nativeHandle=$process.Handle
    if(-not $process.WaitForExit(10000)){throw "Invalid helper request did not stop"}
    if($process.ExitCode -eq 0){throw "Invalid helper request incorrectly succeeded"}
    $after=[Convert]::ToHexString([IO.File]::ReadAllBytes($target))
    if($before -ne $after){throw "The helper followed a log hard link and modified the private fixture"}
    $result=[ordered]@{invalid_helper_rejected=$true;log_hard_link_target_preserved=$true;elevated_font_operation_executed=$false;exit_code=$process.ExitCode}
    $json=$result|ConvertTo-Json
    [IO.File]::WriteAllText((Join-Path $root "result.json"),$json)
    $json
} finally {
    $env:FONTMANAGER_DATA_DIR=$previous
    if($process -and -not $process.HasExited){Stop-Process -Id $process.Id}
}
