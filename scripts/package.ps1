#requires -Version 7.0
<#
.SYNOPSIS
Build and package the Windows x64 portable application without user data.
.EXAMPLE
pwsh -File .\scripts\package.ps1
#>
[CmdletBinding()]
param(
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\dist')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-msvc'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $IsWindows) { throw 'Packaging requires Windows x64 and PowerShell 7.' }
Get-Command cargo -ErrorAction Stop | Out-Null
Get-Command python -ErrorAction Stop | Out-Null

function Write-Utf8([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, [Text.UTF8Encoding]::new($false))
}
function Assert-X64Pe([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    $reader = [IO.BinaryReader]::new($stream)
    try {
        if ($stream.Length -lt 128 -or $reader.ReadUInt16() -ne 0x5A4D) { throw 'Not a Windows executable.' }
        $stream.Position = 0x3C
        $offset = $reader.ReadInt32()
        if ($offset -lt 64 -or $offset -gt $stream.Length - 6) { throw 'Invalid PE header offset.' }
        $stream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'Expected an AMD64/x64 PE executable.'
        }
    } finally { $reader.Dispose() }
}
function Is-Within([string]$Path, [string]$Directory) {
    $prefix = [IO.Path]::GetFullPath($Directory).TrimEnd([char[]]'\/') + [IO.Path]::DirectorySeparatorChar
    return [IO.Path]::GetFullPath($Path).StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}
function Copy-RelativeFile([string]$Source, [string]$DestinationRoot, [string]$Relative) {
    $destination = Join-Path $DestinationRoot $Relative
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($destination)) | Out-Null
    Copy-Item -LiteralPath $Source -Destination $destination
}

Push-Location $root
try {
    & python scripts/check-publication.py --worktree
    if ($LASTEXITCODE -ne 0) { throw 'Public source check failed.' }
    # Always build from the reviewed source; do not accept a prebuilt executable.
    & {
        # Rust can embed absolute dependency paths. Map build-machine roots in this
        # process only; do not persist any personal path in the source tree.
        $previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
        $flags = @('--remap-path-prefix', '.=/fontmanager')
        foreach ($location in @($root, $env:USERPROFILE, $env:CARGO_HOME)) {
            if ([string]::IsNullOrWhiteSpace($location)) { continue }
            $flags += @('--remap-path-prefix', ($location.Replace('\', '/') + '=/build'))
            $flags += @('--remap-path-prefix', ($location.Replace('/', '\') + '=/build'))
        }
        $flags += '-Clink-arg=/PDBALTPATH:FontManager.pdb'
        try {
            $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
            & cargo build --release --locked -p font-app --target $target
            if ($LASTEXITCODE -ne 0) { throw "Release build failed ($LASTEXITCODE)." }
        } finally { $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags }
    }
    # Metadata does not compile code. Offline mode reuses sources fetched by the build.
    $metadataLines = @(& cargo metadata --locked --offline --format-version 1 --filter-platform $target)
    if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed. Restore the locked dependency cache before packaging.' }
    $metadata = ($metadataLines -join "`n") | ConvertFrom-Json
    $app = @($metadata.packages | Where-Object name -eq 'font-app')[0]
    $version = [string]$app.version
    if ($version -notmatch '^[0-9A-Za-z.+-]+$') { throw 'Invalid package version.' }
    $Executable = Join-Path ([string]$metadata.target_directory) "$target\release\FontManager.exe"
    $exe = (Resolve-Path -LiteralPath $Executable).Path
    Assert-X64Pe $exe
    $outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
    foreach ($sourceDirectory in @('docs', 'crates', 'assets', 'scripts')) {
        $source = Join-Path $root $sourceDirectory
        if ($outputRoot -eq $source -or (Is-Within $outputRoot $source)) {
            throw "OutputDirectory must be outside source directory: $sourceDirectory"
        }
    }
    $packageName = "字集-FontManager-$version-windows-x64"
    $runName = $packageName + '-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
    $runRoot = Join-Path $outputRoot $runName
    $payload = Join-Path $runRoot $packageName
    [IO.Directory]::CreateDirectory($outputRoot) | Out-Null
    New-Item -ItemType Directory -Path $runRoot | Out-Null
    New-Item -ItemType Directory -Path $payload | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $payload 'FontManager.exe')
    # This exact reviewed file list is shared by Git and archive checks.
    $publicFiles = @(Get-Content -LiteralPath (Join-Path $root '.public-files') | Where-Object { $_ -and -not $_.StartsWith('#') })
    foreach ($file in $publicFiles) {
        Copy-RelativeFile (Join-Path $root $file) $payload $file
    }

    # Follow only normal/build edges reachable from the app; dev dependencies are not shipped.
    $packages = @{}
    foreach ($package in $metadata.packages) { $packages[[string]$package.id] = $package }
    $nodes = @{}
    foreach ($node in $metadata.resolve.nodes) { $nodes[[string]$node.id] = $node }
    $reachable = [Collections.Generic.HashSet[string]]::new()
    $queue = [Collections.Generic.Queue[string]]::new()
    $queue.Enqueue([string]$app.id)
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if (-not $reachable.Add($id)) { continue }
        foreach ($dependency in $nodes[$id].deps) {
            if (@($dependency.dep_kinds | Where-Object { $_.kind -ne 'dev' }).Count -gt 0) {
                $queue.Enqueue([string]$dependency.pkg)
            }
        }
    }
    # Supplemental texts are reviewed by exact package version and pinned source revision.
    # Never substitute today's upstream license for the version being packaged.
    $supplementalPath = Join-Path $root 'docs\licenses\supplemental-manifest.json'
    $supplementalManifest = Get-Content -LiteralPath $supplementalPath -Raw | ConvertFrom-Json
    if ($supplementalManifest.schema_version -ne 1) { throw 'Unsupported supplemental license manifest.' }
    $supplementalByPackage = @{}
    foreach ($entry in $supplementalManifest.packages) {
        $entryKey = [string]$entry.name + '@' + [string]$entry.version
        if ($supplementalByPackage.ContainsKey($entryKey)) { throw "Duplicate supplemental package: $entryKey" }
        $supplementalByPackage[$entryKey] = $entry
    }
    Copy-RelativeFile $supplementalPath $payload 'docs\licenses\supplemental-manifest.json'
    $supplementalRoot = Join-Path $root 'docs\licenses\supplemental'
    $thirdParty = Join-Path $payload 'third-party'
    [IO.Directory]::CreateDirectory($thirdParty) | Out-Null
    $index = [Collections.Generic.List[object]]::new()
    $missing = [Collections.Generic.List[string]]::new()
    $rows = [Collections.Generic.List[string]]::new()
    $rows.Add('# Locked third-party dependencies')
    $rows.Add('')
    $rows.Add('Generated from Cargo metadata for Windows x64, using reachable normal/build dependencies. SPDX expressions are upstream declarations; copied files and their notices remain authoritative. This is an inventory, not a legal certification.')
    $rows.Add('')
    $rows.Add('| Package | Declared license | Copied license / notice files |')
    $rows.Add('| --- | --- | --- |')
    foreach ($id in ($reachable | Sort-Object)) {
        if ($id -in $metadata.workspace_members) { continue }
        $package = $packages[$id]
        $sourceRoot = Split-Path -Parent ([string]$package.manifest_path)
        $key = "$($package.name)-$($package.version)" -replace '[^0-9A-Za-z._+-]', '_'
        $licenseFiles = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($file in Get-ChildItem -LiteralPath $sourceRoot -Recurse -File -Force) {
            $relative = [IO.Path]::GetRelativePath($sourceRoot, $file.FullName)
            if ($file.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|AUTHORS)([._-].*)?$' -or $relative -match '(^|[\\/])licen[cs]es?[\\/]') {
                $licenseFiles.Add($file.FullName) | Out-Null
            }
        }
        if (-not [string]::IsNullOrWhiteSpace([string]$package.license_file)) {
            $declaredFile = [IO.Path]::GetFullPath((Join-Path $sourceRoot ([string]$package.license_file)))
            if (-not (Is-Within $declaredFile $sourceRoot)) { throw "License file escapes package: $key" }
            if (Test-Path -LiteralPath $declaredFile -PathType Leaf) { $licenseFiles.Add($declaredFile) | Out-Null }
        }
        $copies = [Collections.Generic.List[string]]::new()
        foreach ($source in ($licenseFiles | Sort-Object)) {
            if (-not (Is-Within $source $sourceRoot)) { throw "Unexpected license path: $key" }
            if ([IO.Path]::GetExtension($source) -in @('.ttf', '.otf', '.ttc', '.otc', '.woff', '.woff2', '.pfa', '.pfb')) {
                throw "Font binary unexpectedly selected as a license: $key"
            }
            $relative = "licenses\$key\" + [IO.Path]::GetRelativePath($sourceRoot, $source)
            Copy-RelativeFile $source $thirdParty $relative
            $copies.Add($relative.Replace('\', '/'))
        }
        $supplement = $null
        $supplementKey = [string]$package.name + '@' + [string]$package.version
        if ($supplementalByPackage.ContainsKey($supplementKey)) {
            $supplement = $supplementalByPackage[$supplementKey]
            if ([string]$supplement.license_expression -cne [string]$package.license) {
                throw "Supplemental SPDX expression differs from locked Cargo metadata: $supplementKey"
            }
            if ([string]::IsNullOrWhiteSpace([string]$supplement.selected_license) -or @($supplement.files).Count -eq 0) {
                throw "Incomplete supplemental license choice: $supplementKey"
            }
            foreach ($file in $supplement.files) {
                $source = [IO.Path]::GetFullPath((Join-Path $root ([string]$file.path)))
                if (-not (Is-Within $source $supplementalRoot)) { throw "Supplemental text escapes approved directory: $supplementKey" }
                if ([IO.Path]::GetExtension($source) -in @('.ttf', '.otf', '.ttc', '.otc', '.woff', '.woff2', '.pfa', '.pfb')) {
                    throw "Font binary selected as supplemental license: $supplementKey"
                }
                if ([string]$file.sha256 -notmatch '^[0-9a-f]{64}$' -or (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant() -cne [string]$file.sha256) {
                    throw "Supplemental license checksum mismatch: $($file.path)"
                }
                $relative = "licenses\$key\supplemental\" + [IO.Path]::GetRelativePath($supplementalRoot, $source)
                Copy-RelativeFile $source $thirdParty $relative
                Copy-RelativeFile $source $payload ([string]$file.path)
                $copies.Add($relative.Replace('\', '/'))
            }
        }
        if ($copies.Count -eq 0) { $missing.Add("$($package.name) $($package.version): $($package.license)") }
        $index.Add([ordered]@{
            name = $package.name; version = $package.version; license = $package.license
            authors = @($package.authors); repository = $package.repository; homepage = $package.homepage
            source = $package.source; license_files = $copies.ToArray()
            selected_license = $(if ($null -ne $supplement) { $supplement.selected_license } else { $null })
            supplemental_source_revision = $(if ($null -ne $supplement) { $supplement.vcs_commit } else { $null })
            supplemental_verification_notes = $(if ($null -ne $supplement) { @($supplement.verification_notes) } else { @() })
        })
        $links = @($copies | ForEach-Object { '[' + $_ + '](<' + $_ + '>)' }) -join '<br>'
        if (-not $links) { $links = '**Review required: no license text packaged upstream**' }
        $rows.Add('| ' + $package.name + ' ' + $package.version + ' | ' + ([string]$package.license).Replace('|', '\|') + ' | ' + $links + ' |')
    }
    Write-Utf8 (Join-Path $thirdParty 'dependencies.json') (ConvertTo-Json -InputObject $index.ToArray() -Depth 10)
    Write-Utf8 (Join-Path $thirdParty 'README.md') ($rows -join "`n")
    $review = @('# License review', '', 'Review dependency declarations, copied license/NOTICE files, optional license choices and required attribution before public redistribution. Original GPUI input attribution is retained in the project source; the Apache-2.0 text is included under docs/licenses.', '')
    if ($missing.Count -gt 0) {
        $review += 'The following upstream packages provided no separate license text. Their declared licenses and authors are in dependencies.json; this absence needs review before redistribution:'
        $review += @($missing | ForEach-Object { '- ' + $_ })
        Write-Warning "$($missing.Count) dependencies have no separate license text; inspect third-party/LICENSE-REVIEW.md."
    } else { $review += 'A license/notice file was copied for every listed dependency. Presence alone does not establish that all applicable notices or obligations have been audited.' }
    Write-Utf8 (Join-Path $thirdParty 'LICENSE-REVIEW.md') ($review -join "`n")
    if ($missing.Count -gt 0) { throw 'Cannot package dependencies without a separate license text; inspect third-party/LICENSE-REVIEW.md.' }

    $manifest = [ordered]@{
        app = '字集 FontManager'; version = $version; target = $target
        packaged_at_utc = [DateTime]::UtcNow.ToString('o'); executable_sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
        built_by_this_run = $true; dependency_count = $index.Count
        dependencies_without_separate_license_text = $missing.Count
        user_data_included = $false; font_binaries_included = $false
    }
    Write-Utf8 (Join-Path $payload 'PACKAGE-MANIFEST.json') (ConvertTo-Json $manifest -Depth 5)
    $checksums = foreach ($file in (Get-ChildItem -LiteralPath $payload -Recurse -File | Sort-Object FullName)) {
        (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + [IO.Path]::GetRelativePath($payload, $file.FullName).Replace('\', '/')
    }
    Write-Utf8 (Join-Path $payload 'SHA256SUMS.txt') ($checksums -join "`n")
    $archive = Join-Path $runRoot ($packageName + '.zip')
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($payload, $archive, [IO.Compression.CompressionLevel]::Optimal, $true)
    & python scripts/check-publication.py --zip $archive
    if ($LASTEXITCODE -ne 0) { throw 'Publication ZIP check failed; do not publish this package.' }
    $zipHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Utf8 (Join-Path $runRoot 'SHA256SUMS.txt') ($zipHash + '  ' + [IO.Path]::GetFileName($archive) + "`n")
    [pscustomobject]@{ Directory = $payload; Zip = $archive; SHA256 = $zipHash; DependencyCount = $index.Count; LicenseTextReviewCount = $missing.Count }
} finally { Pop-Location }
