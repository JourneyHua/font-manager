#requires -Version 7.0
<# Verifies the selected ICO against PE resource 1 and, optionally, a live HWND. #>
param(
 [Parameter(Mandatory)][string]$Executable,
 [string]$IconPath = "$PSScriptRoot/../crates/font-app/resources/app-icon.ico",
 [IntPtr]$WindowHandle = [IntPtr]::Zero,
 [string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$IconPath = (Resolve-Path -LiteralPath $IconPath).Path
Add-Type -AssemblyName System.Drawing
if (-not ('FontIconVerification' -as [type])) {
 Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class FontIconVerification {
 [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern IntPtr LoadLibraryExW(string file, IntPtr reserved, uint flags);
 [DllImport("kernel32.dll")] public static extern bool FreeLibrary(IntPtr module);
 [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr FindResourceW(IntPtr module, IntPtr name, IntPtr type);
 [DllImport("kernel32.dll", SetLastError=true)] static extern uint SizeofResource(IntPtr module, IntPtr resource);
 [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr LoadResource(IntPtr module, IntPtr resource);
 [DllImport("kernel32.dll")] static extern IntPtr LockResource(IntPtr resource);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
 [DllImport("user32.dll")] public static extern IntPtr GetClassLongPtrW(IntPtr window, int index);
 [DllImport("user32.dll", SetLastError=true)] public static extern IntPtr LoadImageW(IntPtr module, IntPtr name, uint type, int width, int height, uint flags);
 [DllImport("user32.dll")] public static extern bool DestroyIcon(IntPtr icon);
 [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
 public static byte[] ReadResource(IntPtr module, int type, int id) {
  var found=FindResourceW(module,new IntPtr(id),new IntPtr(type));
  if(found==IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
  uint length=SizeofResource(module,found);
  var loaded=LoadResource(module,found);
  var data=LockResource(loaded);
  if(length==0 || data==IntPtr.Zero) throw new InvalidOperationException("Empty icon resource");
  var bytes=new byte[checked((int)length)];
  Marshal.Copy(data,bytes,0,bytes.Length);
  return bytes;
 }
}
'@
}
function Get-BytesHash([byte[]]$Bytes) {
 $sha=[Security.Cryptography.SHA256]::Create()
 try { [Convert]::ToHexString($sha.ComputeHash($Bytes)).ToLowerInvariant() }
 finally { $sha.Dispose() }
}
[byte[]]$ico=[IO.File]::ReadAllBytes($IconPath)
if ($ico.Length -lt 6 -or [BitConverter]::ToUInt16($ico,0) -ne 0 -or [BitConverter]::ToUInt16($ico,2) -ne 1) { throw 'Invalid selected ICO header' }
$expectedSizes=@(16,20,24,32,40,48,64,96,128,256)
$count=[BitConverter]::ToUInt16($ico,4)
if ($count -ne $expectedSizes.Count) { throw 'Selected ICO does not contain all ten sizes' }
# Resource-data loading does not run the executable or any of its code.
$module=[FontIconVerification]::LoadLibraryExW($Executable,[IntPtr]::Zero,0x22)
if ($module -eq [IntPtr]::Zero) { throw 'Cannot load executable resources' }
$result=[ordered]@{ passed=$false; executable=$Executable; executable_sha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash.ToLowerInvariant(); group_resource_id=1; ico_sha256=(Get-BytesHash $ico); sizes=@(); native_window=$null }
try {
 [byte[]]$group=[FontIconVerification]::ReadResource($module,14,1)
 if ($group.Length -ne 6+14*$count -or [BitConverter]::ToUInt16($group,0) -ne 0 -or [BitConverter]::ToUInt16($group,2) -ne 1 -or [BitConverter]::ToUInt16($group,4) -ne $count) { throw 'PE icon group differs from the selected ICO' }
 for ($i=0; $i -lt $count; $i++) {
  $entry=6+16*$i; $resourceEntry=6+14*$i
  if ($entry+16 -gt $ico.Length) { throw 'Truncated ICO directory' }
  for ($j=0; $j -lt 12; $j++) { if ($ico[$entry+$j] -ne $group[$resourceEntry+$j]) { throw "PE icon metadata differs at size $i" } }
  $size=if ($ico[$entry] -eq 0) { 256 } else { [int]$ico[$entry] }
  if ($size -ne $expectedSizes[$i]) { throw 'Unexpected ICO size order' }
  $length=[BitConverter]::ToUInt32($ico,$entry+8); $offset=[BitConverter]::ToUInt32($ico,$entry+12)
  if ($length -lt 24 -or [long]$offset+$length -gt $ico.Length) { throw 'Invalid ICO frame bounds' }
  [byte[]]$png=$ico[$offset..($offset+$length-1)]
  if ([BitConverter]::ToString($png,0,8) -ne '89-50-4E-47-0D-0A-1A-0A') { throw 'ICO frame is not PNG' }
  $id=[BitConverter]::ToUInt16($group,$resourceEntry+12)
  [byte[]]$embedded=[FontIconVerification]::ReadResource($module,3,$id)
  if ((Get-BytesHash $png) -ne (Get-BytesHash $embedded)) { throw "Embedded icon pixels differ at size $size" }
  $result.sizes += [ordered]@{ size=$size; resource_id=$id; bytes=$length; sha256=(Get-BytesHash $png); matched=$true }
 }
 if ($WindowHandle -ne [IntPtr]::Zero) {
  $native=[FontIconVerification]::SendMessageW($WindowHandle,0x7f,[IntPtr]1,[IntPtr]::Zero)
  $source='WM_GETICON/ICON_BIG'
  if ($native -eq [IntPtr]::Zero) { $native=[FontIconVerification]::GetClassLongPtrW($WindowHandle,-14); $source='window class GCLP_HICON' }
  if ($native -eq [IntPtr]::Zero) { throw 'Live window has no native icon' }
  # Borrow the app-owned handle. Only the separately loaded comparison icon is destroyed.
  $actualBitmap=[Drawing.Icon]::FromHandle($native).ToBitmap()
  $expected=[IntPtr]::Zero; $expectedBitmap=$null
  try {
   $expected=[FontIconVerification]::LoadImageW($module,[IntPtr]1,1,$actualBitmap.Width,$actualBitmap.Height,0)
   if ($expected -eq [IntPtr]::Zero) { throw 'Cannot load comparison icon at the actual native size' }
   $expectedBitmap=[Drawing.Icon]::FromHandle($expected).ToBitmap()
   if ($actualBitmap.Size -ne $expectedBitmap.Size) { throw 'Native icon size differs' }
   $different=0
   for ($y=0; $y -lt $actualBitmap.Height; $y++) { for ($x=0; $x -lt $actualBitmap.Width; $x++) { if ($actualBitmap.GetPixel($x,$y).ToArgb() -ne $expectedBitmap.GetPixel($x,$y).ToArgb()) { $different++ } } }
   if ($different -ne 0) { throw "Live native icon differs by $different pixels" }
   if ($OutputDirectory) {
    [void][IO.Directory]::CreateDirectory($OutputDirectory)
    $actualBitmap.Save((Join-Path $OutputDirectory 'native-icon.png'),[Drawing.Imaging.ImageFormat]::Png)
    $expectedBitmap.Save((Join-Path $OutputDirectory 'native-icon-expected.png'),[Drawing.Imaging.ImageFormat]::Png)
   }
   $result.native_window=[ordered]@{ source=$source; width=$actualBitmap.Width; height=$actualBitmap.Height; default_system_width=[FontIconVerification]::GetSystemMetrics(11); different_pixels=$different; matched=$true; taskbar_source='inherits native window/class icon' }
  } finally {
   $actualBitmap.Dispose()
   if ($expectedBitmap) { $expectedBitmap.Dispose() }
   if ($expected -ne [IntPtr]::Zero) { [void][FontIconVerification]::DestroyIcon($expected) }
  }
 }
 $result.passed=$true
} finally { [void][FontIconVerification]::FreeLibrary($module) }
if ($OutputDirectory) {
 [void][IO.Directory]::CreateDirectory($OutputDirectory)
 [IO.File]::WriteAllText((Join-Path $OutputDirectory 'icon-validation.json'),($result | ConvertTo-Json -Depth 20),[Text.UTF8Encoding]::new($false))
}
$result
