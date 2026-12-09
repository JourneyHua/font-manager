#requires -Version 7.0
<#
.SYNOPSIS
Run isolated tests, doctor, and a read-only scan; never install/uninstall fonts.
.EXAMPLE
pwsh -File .\scripts\test.ps1 -IncludeApp -Executable .\target\debug\FontManager.exe
#>
[CmdletBinding()]
param(
    [switch]$IncludeApp,
    [switch]$SkipCargoTests,
    [string]$Executable,
    [string[]]$ScanPath = @(),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\.local\verification'),
    [ValidateRange(1, 3600)][int]$ProcessTimeoutSeconds = 300
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $IsWindows) { throw 'This verification script targets Windows and PowerShell 7.' }
$outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
$runRoot = Join-Path $outputRoot ((Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
[IO.Directory]::CreateDirectory($outputRoot) | Out-Null
New-Item -ItemType Directory -Path $runRoot | Out-Null
$previousData = [Environment]::GetEnvironmentVariable('FONTMANAGER_DATA_DIR', 'Process')
$results = [Collections.Generic.List[object]]::new()

function Write-Utf8([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, [Text.UTF8Encoding]::new($false))
}
function Invoke-RecordedProcess([string]$File, [string[]]$Arguments, [string]$Label, [int]$TimeoutSeconds) {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $File
    $info.WorkingDirectory = $root
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
    $info.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)
    foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $info
    $timer = [Diagnostics.Stopwatch]::StartNew()
    try {
        if (-not $process.Start()) { throw "Could not start $Label." }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            $process.Kill($true)
            $process.WaitForExit()
            Write-Utf8 (Join-Path $runRoot "$Label.stdout.log") $stdoutTask.GetAwaiter().GetResult()
            Write-Utf8 (Join-Path $runRoot "$Label.stderr.log") $stderrTask.GetAwaiter().GetResult()
            throw "$Label exceeded $TimeoutSeconds seconds; logs were preserved."
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        Write-Utf8 (Join-Path $runRoot "$Label.stdout.log") $stdout
        Write-Utf8 (Join-Path $runRoot "$Label.stderr.log") $stderr
        $results.Add([ordered]@{ step = $Label; exit_code = $process.ExitCode; seconds = $timer.Elapsed.TotalSeconds })
        if ($process.ExitCode -ne 0) { throw "$Label failed ($($process.ExitCode)); inspect logs in $runRoot." }
        return $stdout
    } finally { $timer.Stop(); $process.Dispose() }
}

Push-Location $root
try {
    $env:FONTMANAGER_DATA_DIR = Join-Path $runRoot 'data'
    [IO.Directory]::CreateDirectory($env:FONTMANAGER_DATA_DIR) | Out-Null
    if (-not $SkipCargoTests) {
        $cargo = (Get-Command cargo -CommandType Application -ErrorAction Stop).Source
        $cargoArguments = @('test', '--locked', '-p', 'font-core', '-p', 'font-sources', '-p', 'font-platform')
        if ($IncludeApp) { $cargoArguments += @('-p', 'font-app') }
        Write-Host 'Running Cargo tests. Platform tests use a temporary simulated backend; network smoke tests stay ignored.'
        $cargoOutput = Invoke-RecordedProcess $cargo $cargoArguments 'cargo-tests' 3600
        Write-Host $cargoOutput
    }
    if ([string]::IsNullOrWhiteSpace($Executable)) {
        $candidates = @()
        if ($env:CARGO_TARGET_DIR) {
            $candidates += (Join-Path $env:CARGO_TARGET_DIR 'debug\FontManager.exe')
            $candidates += (Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\debug\FontManager.exe')
        }
        $candidates += (Join-Path $root 'target\debug\FontManager.exe')
        $candidates += (Join-Path $root 'target\x86_64-pc-windows-msvc\debug\FontManager.exe')
        $Executable = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    }
    if ($Executable) {
        $exe = (Resolve-Path -LiteralPath $Executable).Path
        $doctorOutput = Invoke-RecordedProcess $exe @('doctor') 'doctor' $ProcessTimeoutSeconds
        $doctor = $doctorOutput | ConvertFrom-Json
        if ($doctor.app -ne '字集 FontManager' -or [int]$doctor.catalog_families -lt 1000) { throw 'Doctor did not return the expected app/catalog.' }
        if ([IO.Path]::GetFullPath([string]$doctor.data_directory).TrimEnd([char[]]'\/') -ne [IO.Path]::GetFullPath($env:FONTMANAGER_DATA_DIR).TrimEnd([char[]]'\/')) {
            throw 'Doctor used an unexpected data directory.'
        }
        $scanArguments = @('scan') + @($ScanPath)
        Write-Host 'Scanning fonts read-only. Existing system fonts are read as fixtures; files/registry are not changed.'
        $scanOutput = Invoke-RecordedProcess $exe $scanArguments 'readonly-scan' $ProcessTimeoutSeconds
        $scan = $scanOutput | ConvertFrom-Json
        if ($null -eq $scan.fonts -or $null -eq $scan.issues) { throw 'Scan result has an unexpected JSON shape.' }
        Write-Utf8 (Join-Path $runRoot 'doctor.json') $doctorOutput
        Write-Utf8 (Join-Path $runRoot 'scan.json') $scanOutput
        $results.Add([ordered]@{ step = 'scan-summary'; faces = @($scan.fonts).Count; issues = @($scan.issues).Count })
    } else {
        Write-Warning 'No existing debug executable found: doctor/read-only scan were skipped. Build font-app first or pass -Executable explicitly.'
        $results.Add([ordered]@{ step = 'doctor-and-scan'; status = 'skipped'; reason = 'no existing executable' })
    }
    Write-Host "Verification output: $runRoot"
} finally {
    try {
        Write-Utf8 (Join-Path $runRoot 'summary.json') (ConvertTo-Json -InputObject $results.ToArray() -Depth 6)
    } finally {
        [Environment]::SetEnvironmentVariable('FONTMANAGER_DATA_DIR', $previousData, 'Process')
        Pop-Location
    }
}
