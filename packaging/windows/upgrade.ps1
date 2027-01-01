param(
  [ValidateSet('Probe','Prepare','Commit','Uninstall')] [string]$Action,
  [ValidatePattern('^[a-f0-9]{32}$')] [string]$TestId,
  [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
if ($env:COOP_OWNER) {
  $sid = [Security.Principal.SecurityIdentifier]::new($env:COOP_OWNER).Value
}
$target = $env:COOP_TARGET
$scope = if ($env:COOP_SCOPE -eq 'all') { 'LM' } else { 'CU' }
$appId = 'io.coopcode.desktop'
$guid = '5fbfe377-540b-5bd4-acc9-ba74e6ea42f2'
$arp = 'Software\Microsoft\Windows\CurrentVersion\Uninstall'
$legacyNames = @('Co-op Code','Co-op Code (Beta)','Co-op Code (Nightly)','CoopCode')
$legacyExe = @($legacyNames | ForEach-Object { "$_.exe" })
$uninstallers = @('Uninstall-CoopCode.exe') + @($legacyNames | ForEach-Object { "Uninstall $_.exe" })
$clients = $legacyExe + @('coop-desktop.exe','coop-server.exe','coop-resource-monitor.exe','coop-cef-sidecar.exe')
$markers = @('.git','Cargo.toml','pnpm-workspace.yaml','statev2.sqlite','userdata')
$ini = Join-Path $PSScriptRoot 'paths.ini'
$snapshot = Join-Path $PSScriptRoot 'previous.txt'

function Test-Reparse($path) {
  return ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) -ne 0
}

function Get-SafePath([string]$raw) {
  $path = $raw.Trim().Trim('"',' ').Replace('/','\').TrimEnd('\','"',' ')
  if ($path -notmatch '^[A-Z]:\\[^:*?"<>|\x00-\x1f]+$' -or $path.Length -gt 220 -or
      $path -match '([. ](\\|$)|\\(userdata|statev2\.sqlite|\.git|\.coop-code)(\\|$))' -or
      [IO.Path]::GetFullPath($path) -ne $path) { return }
  if ($TestId -and (!$env:COOP_TEST_DIR -or !$path.StartsWith("$env:COOP_TEST_DIR\", [StringComparison]::OrdinalIgnoreCase))) { return }
  $dir = [IO.DirectoryInfo]::new($path)
  while ($dir -and $dir.Parent) {
    if ($dir.Attributes -ne -1 -and ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return }
    if ($dir.Exists) {
      # An 8.3 alias must not make the new target look like a second installation.
      if ($dir.Name.Contains('~') -and (Get-Item -LiteralPath $dir.FullName -Force).FullName -ne $dir.FullName) { return }
      if ($dir.FullName -eq $env:windir -or $dir.Name -eq 'userdata') { return }
      foreach ($marker in $markers[0..3]) {
        if (Test-Path -LiteralPath (Join-Path $dir.FullName $marker)) { return }
      }
    } elseif (Test-Path -LiteralPath $dir.FullName) { return }
    $dir = $dir.Parent
  }
  return $path
}

function Test-Installed($dir) {
  if (!$dir -or ![IO.Directory]::Exists($dir)) { return $false }
  $native = [IO.File]::Exists("$dir\coop-desktop.exe") -and
    ([IO.File]::Exists("$dir\Uninstall-CoopCode.exe") -or [IO.File]::Exists("$dir\coop-server.exe"))
  $electron = [IO.File]::Exists("$dir\resources\app.asar") -and
    ($legacyExe + $uninstallers | Where-Object { [IO.File]::Exists("$dir\$_") } | Select-Object -First 1)
  return $native -or $electron
}

function Get-Slots {
  foreach ($view in 64,32) {
    foreach ($hive in 'CU','LM') {
      $kind = if ($hive -eq 'CU') { 'Users' } else { 'LocalMachine' }
      $prefix = if ($hive -eq 'CU') { "$sid\" } else { '' }
      if ($TestId) {
        $kind = 'CurrentUser'
        $prefix = "Software\CoopCodeInstallerTest\$TestId\$hive$view\"
      }
      $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey($kind, "Registry$view")
      [pscustomobject]@{ Base=$base; Prefix=$prefix; Hive=$hive; View=$view }
    }
  }
}

function Get-Registrations {
  foreach ($slot in $slots) {
    $root = $slot.Base.OpenSubKey($slot.Prefix + $arp)
    $keys = @($guid,"{$guid}")
    if ($root) { $keys += $root.GetSubKeyNames(); $root.Dispose() }
    foreach ($name in ($keys | Sort-Object -Unique)) {
      $legacy = $name -in $guid,"{$guid}"
      $key = $slot.Base.OpenSubKey($slot.Prefix + "$arp\$name")
      $app = if ($legacy) { $slot.Base.OpenSubKey($slot.Prefix + "Software\$name") }
      if (!$key -and !$app) { continue }
      try {
        $command = if ($key) { [string]$key.GetValue('UninstallString') }
        if (!$legacy -and $name -ne $appId -and $key.GetValue('DisplayName') -notmatch '^Co-?op ?Code( \((Beta|Nightly)\))?( v?\d[\w.+-]*)?$') { continue }
        $exe = if ($command -match '^\s*"([^"<>|?*]+\.exe)"(?:\s|$)|^\s*([^"<>|?*\r\n]+?\.exe)(?:\s|$)') {
          if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
        }
        if (!$legacy -and $name -ne $appId) {
          if (!$exe -or [IO.Path]::GetFileName($exe) -notin $uninstallers) { continue }
          $legacy = [IO.Path]::GetFileName($exe) -ne 'Uninstall-CoopCode.exe'
        }
        $paths = @(
          if ($key) { $key.GetValue('InstallLocation') }
          if ($app) { $app.GetValue('InstallLocation') }
          if ($exe -and [IO.Path]::GetFileName($exe) -in $uninstallers) { [IO.Path]::GetDirectoryName($exe) }
          if ($legacy -and $key -and $key.GetValue('DisplayIcon') -match '^\s*"?([^"<>|?*]+\\(?:uninstallerIcon\.ico|Co-op Code(?: \((?:Beta|Nightly)\))?\.exe))"?(?:,\d+)?\s*$') {
            [IO.Path]::GetDirectoryName($Matches[1])
          }
        )
        $dir = foreach ($value in $paths) {
          if (!$value) { continue }
          $candidate = Get-SafePath $value
          if (Test-Installed $candidate) { $candidate; break }
        }
        [pscustomobject]@{ Slot=$slot; Name=$name; Legacy=$legacy; Dir=$dir; App=[bool]$app; Key=[bool]$key }
      } finally {
        if ($key) { $key.Dispose() }
        if ($app) { $app.Dispose() }
      }
    }
  }
}

function Get-Folders($hive) {
  if ($TestId) { return @("$env:COOP_TEST_DIR\$hive\Desktop","$env:COOP_TEST_DIR\$hive\Programs") }
  if ($hive -eq 'LM') {
    return @([Environment]::GetFolderPath('CommonDesktopDirectory'),[Environment]::GetFolderPath('CommonPrograms'))
  }
  $shell = [Microsoft.Win32.Registry]::Users.OpenSubKey("$sid\Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders")
  try { return @($shell.GetValue('Desktop'),$shell.GetValue('Programs')) } finally { $shell.Dispose() }
}

function Get-OldLinks($hive, $owned) {
  foreach ($folder in $folders[$hive]) {
    if (![IO.Directory]::Exists($folder)) { continue }
    foreach ($file in [IO.Directory]::EnumerateFiles($folder,'*.lnk')) {
      if ([IO.Path]::GetFileNameWithoutExtension($file) -notmatch '^Co-?op ?Code( \((Beta|Nightly|\d+)\))?( - Copy)?$' -or (Test-Reparse $file)) { continue }
      $dest = $shellLinks.CreateShortcut($file).TargetPath
      if ($dest -and [IO.Path]::GetFileName($dest) -in $clients -and [IO.Path]::GetDirectoryName($dest) -in $owned) { $file }
    }
  }
}

function Stop-Clients($dirs) {
  if (!$dirs) { return }
  $parents = @{}
  foreach ($p in Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId) {
    $parents[[int]$p.ProcessId] = [int]$p.ParentProcessId
  }
  $excluded = [Collections.Generic.HashSet[int]]::new()
  for ($i = $PID; $i -and $excluded.Add($i); $i = $parents[$i]) {}
  $processes = foreach ($p in [Diagnostics.Process]::GetProcesses()) {
    try {
      if ($excluded.Contains($p.Id) -or ($p.ProcessName + '.exe') -notin $clients) { continue }
      $path = $p.MainModule.FileName
    } catch { continue }
    if (!$path) { continue }
    $dir = [IO.Path]::GetDirectoryName($path)
    if ($dir -in $dirs -or ($p.ProcessName -eq 'coop-resource-monitor' -and
        $dir -in @($dirs | ForEach-Object { "$_\resources\resource-monitor" }))) {
      if (!$p.HasExited) {
        if (!('CoopTray' -as [type])) {
          Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CoopTray {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
  public static bool QuitTray(uint pid) {
    IntPtr h = IntPtr.Zero;
    while ((h = FindWindowEx(IntPtr.Zero, h, "CoopCodeTrayHostWindow", "Co-op Code Tray")) != IntPtr.Zero) {
      uint owner;
      if (GetWindowThreadProcessId(h, out owner) != 0 && owner == pid) {
        PostMessage(h, 0x111, (IntPtr)1002, IntPtr.Zero);
        return true;
      }
    }
    return false;
  }
  public static void CloseTopWindows(uint pid) {
    EnumWindows((h, _) => {
      uint owner;
      if (GetWindowThreadProcessId(h, out owner) != 0 && owner == pid && IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) {
        PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero);
      }
      return true;
    }, IntPtr.Zero);
  }
}
'@
        }
        $sentTrayQuit = ($p.ProcessName -eq 'coop-desktop') -and [CoopTray]::QuitTray($p.Id)
        if (!$sentTrayQuit -and !$p.HasExited) {
          [CoopTray]::CloseTopWindows($p.Id)
        }
        $p
      }
    }
  }
  foreach ($p in $processes) {
    if (!$p.WaitForExit(12000)) {
      Write-Output "Exit $($p.ProcessName) from the system tray."
      exit 3
    }
  }
}

function Remove-Empty($path) {
  if ([IO.Directory]::Exists($path) -and ![IO.Directory]::GetFileSystemEntries($path).Length) {
    [IO.Directory]::Delete($path)
  }
}

function Remove-PayloadTree($path) {
  if (![IO.Directory]::Exists($path)) { return }
  if (Test-Reparse $path) { throw "Linked folder: $path" }
  $entries = [IO.Directory]::GetFileSystemEntries($path)
  foreach ($entry in $entries) {
    if ([IO.Path]::GetFileName($entry) -in $markers[0..3]) { return }
  }
  foreach ($entry in $entries) {
    if ([IO.Path]::GetFileName($entry) -eq 'userdata') { continue }
    if (Test-Reparse $entry) { throw "Linked file: $entry" }
    if ([IO.Directory]::Exists($entry)) { Remove-PayloadTree $entry }
    else { [IO.File]::Delete($entry) }
  }
  Remove-Empty $path
}

function Remove-Payload($dir, [switch]$Replacing) {
  if (!(Get-SafePath $dir) -or !(Test-Installed $dir)) { throw "Unrecognized install: $dir" }
  $files = $legacyExe + $uninstallers + @('uninstallerIcon.ico','libnode.dll','ffmpeg.dll','libEGL.dll',
    'libGLESv2.dll','vk_swiftshader.dll','vk_swiftshader_icd.json','vulkan-1.dll','libvulkan-1.dll',
    'd3dcompiler_47.dll','dxcompiler.dll','dxil.dll','chrome_elf.dll','icudtl.dat','v8_context_snapshot.bin',
    'snapshot_blob.bin','LICENSES.chromium.html','LICENSE.electron.txt','version','resources\app.asar',
    'resources\server.asar','resources\elevate.exe','resources\app-update.yml','resources\LICENSE',
    'resources\THIRD-PARTY-NOTICES.txt','coop-resource-monitor.exe')
  $trees = @('locales','swiftshader','preview-runtime','resources\app.asar.unpacked','resources\server.asar.unpacked',
    'resources\node_modules','resources\resource-monitor','resources\server-compile-cache','resources\cursor-sdk',
    'resources\wsl-runtime','resources\playwright-core')
  if (!$Replacing) {
    $files += @('coop-desktop.exe','coop-server.exe','resources\payloads\coop-server-linux-x86_64-musl')
    $trees += 'extensions\embedded-browser-cef','resources\web'
  }
  foreach ($parent in 'resources','resources\payloads','extensions') {
    if ([IO.Directory]::Exists("$dir\$parent") -and !(Get-SafePath "$dir\$parent")) { throw "Protected: $dir\$parent" }
  }
  foreach ($tree in $trees) { Remove-PayloadTree "$dir\$tree" }
  foreach ($pak in [IO.Directory]::GetFiles($dir,'*.pak')) { [IO.File]::Delete($pak) }
  foreach ($file in $files) {
    if ($file -eq 'Uninstall-CoopCode.exe' -and ($Action -eq 'Uninstall' -or $Replacing)) { continue }
    if ([IO.File]::Exists("$dir\$file")) { [IO.File]::Delete("$dir\$file") }
  }
  if (!$Replacing) {
    foreach ($sub in 'resources\payloads','resources','extensions') { Remove-Empty "$dir\$sub" }
    Remove-Empty $dir
  }
}

function Set-ToastRegistration($slot, $directory, [switch]$Remove) {
  $path = $slot.Prefix + "Software\Classes\AppUserModelId\$appId"
  $icon = "$directory\resources\web\icon-192x192.png"
  $activator = '{68966E96-F619-48B4-A32B-0769E7C4F01D}'
  try {
    if ($Remove) {
      $key = $slot.Base.OpenSubKey($path)
      if (!$key) { return }
      try {
        $ours = $key.GetValue('IconUri') -eq $icon -and $key.GetValue('CustomActivator') -eq $activator
      } finally { $key.Dispose() }
      if ($ours) { $slot.Base.DeleteSubKey($path, $false) }
      return
    }
    $key = $slot.Base.CreateSubKey($path)
    try {
      $key.SetValue('DisplayName', 'Co-op Code')
      $key.SetValue('IconUri', $icon)
      $key.SetValue('CustomActivator', $activator)
    } finally { $key.Dispose() }
  } catch {
    # Desktop validates this optional registration before enabling native delivery.
    Write-Warning "Could not update Windows notification registration ($Action). $($_.Exception.Message)"
  }
}

function Invoke-Upgrade {
  $paths = @('[paths]',"Sid=$sid")
  if (!$Offline) {
    $slots = @(Get-Slots)
    $records = @(Get-Registrations)
    $owned = @($records | Where-Object Dir | ForEach-Object { $_.Dir })
    $folders = @{ LM=(Get-Folders LM); CU=(Get-Folders CU) }
    $shellLinks = New-Object -ComObject WScript.Shell
    foreach ($hive in 'CU','LM') {
      foreach ($folder in $folders[$hive]) {
        if (!$folder -or !(Get-SafePath $folder)) { throw "Invalid shortcut folder: $folder" }
      }
    }
    if ($Action -eq 'Probe') {
      $machine = @($records | Where-Object { $_.Slot.Hive -eq 'LM' }).Count -gt 0 -or @(Get-OldLinks LM $owned).Count -gt 0
      $paths += "Machine=$([int]$machine)"
      foreach ($hive in 'CU','LM') {
        foreach ($type in 'Legacy','Native') {
          $row = $records | Where-Object { $_.Dir -and $_.Slot.Hive -eq $hive -and $_.Legacy -eq ($type -eq 'Legacy') } | Select-Object -First 1
          $paths += "$type$hive=$($row.Dir)"
        }
      }
      [IO.File]::WriteAllLines($ini,$paths,[Text.Encoding]::Unicode)
      return
    }
  }
  if (!$target -or (Get-SafePath $target) -ne $target) { throw "Protected or invalid directory: $target" }
  $installed = Test-Installed $target
  if ($Action -eq 'Prepare') {
    if (!$installed -and [IO.Directory]::Exists($target) -and [IO.Directory]::GetFileSystemEntries($target).Length) {
      throw "Choose an empty directory or a Co-op Code installation: $target"
    }
    $old = @($records | Where-Object { $_.Dir -and $_.Dir -ne $target } | ForEach-Object { $_.Dir } | Sort-Object -Unique)
    foreach ($dir in $old) {
      if ($dir.StartsWith("$target\",[StringComparison]::OrdinalIgnoreCase) -or
          $target.StartsWith("$dir\",[StringComparison]::OrdinalIgnoreCase)) { throw 'Overlapping installation directories' }
    }
    if (!$Offline) {
      foreach ($folder in $folders[$scope]) {
        $link = "$folder\Co-op Code.lnk"
        if ([IO.File]::Exists($link) -and $link -notin @(Get-OldLinks $scope ($owned + $target))) { throw "Unrelated shortcut: $link" }
      }
      $paths += "Desktop=$($folders[$scope][0])","Programs=$($folders[$scope][1])"
      [IO.File]::WriteAllLines($ini,$paths,[Text.Encoding]::Unicode)
      [IO.File]::WriteAllLines($snapshot,[string[]]$old)
    }
    if ($installed) {
      foreach ($parent in 'resources','resources\payloads','extensions') {
        if (!(Get-SafePath "$target\$parent")) { throw "Protected: $target\$parent" }
      }
      foreach ($file in 'coop-desktop.exe','coop-server.exe','Uninstall-CoopCode.exe','resources\payloads\coop-server-linux-x86_64-musl') {
        $item = [IO.FileInfo]::new("$target\$file")
        if ($item.Attributes -ne -1 -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Linked executable: $file" }
      }
      $old += $target
    }
    Stop-Clients $old
    if ($installed) {
      Remove-PayloadTree "$target\resources\web"
      if ([IO.Directory]::Exists("$target\resources\web")) { throw 'Protected content in resources\web' }
      if ($Offline) { Remove-Payload $target -Replacing }
    }
    return
  }
  if (!$installed) { throw "Unrecognized install: $target" }
  if ($Action -eq 'Uninstall') {
    Stop-Clients @($target)
    Remove-Payload $target
    if ($Offline) { return }
    $records = @($records | Where-Object { $_.Dir -eq $target -and $_.Name -eq $appId -and $_.Slot.Hive -eq $scope })
  } else {
    $current = @($records | Where-Object { $_.Slot.Hive -eq $scope -and $_.Slot.View -eq 64 -and $_.Name -eq $appId -and $_.Dir -eq $target })
    if ($current.Count -ne 1) { throw 'New uninstall entry was not saved' }
    Set-ToastRegistration $current[0].Slot $target
    foreach ($folder in $folders[$scope]) {
      if ($shellLinks.CreateShortcut("$folder\Co-op Code.lnk").TargetPath -ne "$target\coop-desktop.exe") { throw "Invalid shortcut: $folder" }
    }
    Remove-Payload $target -Replacing
    $previous = [IO.File]::ReadAllLines($snapshot)
    foreach ($dir in $previous) {
      if ($dir -eq $target) { throw 'Refusing to remove the current installation' }
      Remove-Payload $dir
    }
    $owned = @($target) + $previous
  }
  foreach ($hive in 'CU','LM') {
    if ($Action -eq 'Uninstall' -and $hive -ne $scope) { continue }
    foreach ($link in Get-OldLinks $hive $owned) {
      if ($Action -eq 'Commit' -and $hive -eq $scope -and [IO.Path]::GetFileName($link) -eq 'Co-op Code.lnk') { continue }
      if ($Action -eq 'Uninstall' -and $shellLinks.CreateShortcut($link).TargetPath -ne "$target\coop-desktop.exe") { continue }
      [IO.File]::Delete($link)
    }
  }
  foreach ($row in $records) {
    $slot = $row.Slot
    if ($Action -eq 'Commit' -and $slot.Hive -eq $scope -and $row.Name -eq $appId -and
        ($slot.View -eq 64 -or (!$TestId -and $scope -eq 'CU'))) { continue }
    if ($slot.View -eq 64 -and $row.Name -eq $appId -and $row.Dir) {
      Set-ToastRegistration $slot $row.Dir -Remove
    }
    if ($row.Key) { $slot.Base.DeleteSubKeyTree($slot.Prefix + "$arp\$($row.Name)",$false) }
    if ($row.App) { $slot.Base.DeleteSubKeyTree($slot.Prefix + "Software\$($row.Name)",$false) }
  }
}

try { Invoke-Upgrade } catch {
  Write-Output "${Action}: $($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
  exit 2
}
