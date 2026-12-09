#requires -Version 7.0
[CmdletBinding()]
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
Push-Location $root
try {
    & python -c "import sys; assert sys.version_info >= (3, 10)"
    if ($LASTEXITCODE -ne 0) { throw 'Python 3.10+ is required.' }
    $current = & git config --get core.hooksPath
    if ($LASTEXITCODE -notin @(0, 1)) { throw 'Cannot read Git hook configuration.' }
    if ($current -and $current -ne '.githooks') { throw 'Existing hooks must be integrated before changing core.hooksPath.' }
    & git config --local core.hooksPath .githooks
    if ($LASTEXITCODE -ne 0) { throw 'Cannot enable publication hooks.' }
    Write-Host 'Publication checks enabled for commits and every pushed branch/tag history.'
} finally { Pop-Location }
