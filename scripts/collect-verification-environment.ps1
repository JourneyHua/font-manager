#requires -Version 7.0
$ErrorActionPreference="Stop"
$os=Get-CimInstance Win32_OperatingSystem
$gpu=@(Get-CimInstance Win32_VideoController|Select-Object Name,DriverVersion)
[pscustomobject]@{os=$os.Caption;version=$os.Version;architecture=$os.OSArchitecture;gpu=$gpu;rust=((& rustc --version)-join "");cargo=((& cargo --version)-join "");powershell=$PSVersionTable.PSVersion.ToString()}|ConvertTo-Json -Depth 4
