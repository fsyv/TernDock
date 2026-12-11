param([int]$SourceProcessId)

$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class NetcattyDragAcceptance {
  [StructLayout(LayoutKind.Sequential)] public struct Point { public int X; public int Y; }
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left; public int Top; public int Right; public int Bottom; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int command);
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int metric);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref Point origin);
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(Point point);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
}
'@
[void][NetcattyDragAcceptance]::SetProcessDPIAware()
$source = (Get-Process -Id $SourceProcessId).MainWindowHandle
if ($source -eq [IntPtr]::Zero) { throw 'Netcatty has no test window' }
$folder = $env:NETCATTY_TEST_EXPLORER_TARGET
$shell = New-Object -ComObject Shell.Application
$previous = @($shell.Windows() | ForEach-Object { $_.HWND })
$explorer = $null
$elevatedFixtureZOrder = $false
$pressed = $false
$control = $false
try {
  $shell.Explore($folder)
  $until = [DateTime]::UtcNow.AddSeconds(10)
  do {
    foreach ($candidate in $shell.Windows()) {
      if ($candidate.HWND -in $previous) { continue }
      try {
        if ($candidate.Document.Folder.Self.Path -eq $folder) {
          $explorer = $candidate
          break
        }
      } catch {}
    }
    if (!$explorer) { Start-Sleep -Milliseconds 100 }
  } while (!$explorer -and [DateTime]::UtcNow -lt $until)
  if (!$explorer) { throw 'Could not open a dedicated Explorer window for the fixture' }
  $target = [IntPtr][long]$explorer.HWND
  $width = [NetcattyDragAcceptance]::GetSystemMetrics(0)
  $height = [NetcattyDragAcceptance]::GetSystemMetrics(1)
  $sourceWidth = [Math]::Max(1000, [int]($width * .56))
  $targetWidth = [Math]::Min(750, [int]($width * .49))
  [void][NetcattyDragAcceptance]::ShowWindow($source, 9)
  [void][NetcattyDragAcceptance]::ShowWindow($target, 9)
  $elevatedFixtureZOrder = $true
  $topmost = [IntPtr](-1)
  if (![NetcattyDragAcceptance]::SetWindowPos($source, $topmost, 5, 5, $sourceWidth, [int]($height * .84), 16) -or
      ![NetcattyDragAcceptance]::SetWindowPos($target, $topmost, $width - $targetWidth - 8, 40, $targetWidth, [int]($height * .75), 16)) {
    throw 'Could not position the two dedicated fixture windows'
  }
  Start-Sleep -Milliseconds 250
  $origin = [NetcattyDragAcceptance+Point]::new()
  $client = [NetcattyDragAcceptance+Rect]::new()
  $destination = [NetcattyDragAcceptance+Rect]::new()
  if (![NetcattyDragAcceptance]::ClientToScreen($source, [ref]$origin) -or
      ![NetcattyDragAcceptance]::GetClientRect($source, [ref]$client) -or
      ![NetcattyDragAcceptance]::GetWindowRect($target, [ref]$destination)) { throw 'Could not locate native windows' }
  $dropX = $destination.Right - 100
  $dropY = [int](($destination.Top + $destination.Bottom) / 2)
  if ($dropX -le $origin.X + $client.Right + 20) { throw 'The fixture requires enough desktop width to expose both windows' }
  $ready = @{ x = $origin.X; y = $origin.Y; width = $client.Right; height = $client.Bottom } | ConvertTo-Json -Compress
  [Console]::WriteLine("NETCATTY_DRAG_READY $ready")
  $line = [Console]::ReadLine()
  if (!$line) { throw 'No source row was provided' }
  $cursor = $line | ConvertFrom-Json
  $sourcePoint = [NetcattyDragAcceptance+Point]::new()
  $sourcePoint.X = $cursor.x
  $sourcePoint.Y = $cursor.y
  if (![NetcattyDragAcceptance]::SetWindowPos($target, $topmost, 0, 0, 0, 0, 19)) {
    throw 'Could not place the dedicated Explorer fixture above overlapping windows'
  }
  $targetPoint = [NetcattyDragAcceptance+Point]::new()
  $sourceWindow = [NetcattyDragAcceptance]::GetAncestor([NetcattyDragAcceptance]::WindowFromPoint($sourcePoint), 2)
  $targetWindow = [IntPtr]::Zero
  $until = [DateTime]::UtcNow.AddSeconds(3)
  while ($targetWindow -ne $target -and [DateTime]::UtcNow -lt $until) {
    foreach ($point in @(@($dropX, $dropY), @($dropX, ($dropY + 75)), @($dropX, ($dropY - 75)), @(($dropX - 60), $dropY))) {
      if ($point[0] -le $origin.X + $client.Right + 20) { continue }
      $targetPoint.X = $point[0]
      $targetPoint.Y = $point[1]
      $targetWindow = [NetcattyDragAcceptance]::GetAncestor([NetcattyDragAcceptance]::WindowFromPoint($targetPoint), 2)
      if ($targetWindow -eq $target) { break }
    }
    if ($targetWindow -ne $target) { Start-Sleep -Milliseconds 80 }
  }
  if ($sourceWindow -ne $source -or $targetWindow -ne $target) {
    throw "The fixture windows are obscured (source matched: $($sourceWindow -eq $source), Explorer matched: $($targetWindow -eq $target))"
  }
  [void][NetcattyDragAcceptance]::SetCursorPos($cursor.x, $cursor.y)
  [NetcattyDragAcceptance]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
  $pressed = $true
  Start-Sleep -Milliseconds 110
  [void][NetcattyDragAcceptance]::SetCursorPos($cursor.x + 16, $cursor.y)
  Start-Sleep -Milliseconds 450
  [NetcattyDragAcceptance]::keybd_event(17, 0, 0, [UIntPtr]::Zero)
  $control = $true
  [void][NetcattyDragAcceptance]::SetCursorPos($targetPoint.X, $targetPoint.Y)
  Start-Sleep -Milliseconds 380
  [NetcattyDragAcceptance]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
  $pressed = $false
  [NetcattyDragAcceptance]::keybd_event(17, 0, 2, [UIntPtr]::Zero)
  $control = $false
  Start-Sleep -Milliseconds 380
} finally {
  if ($pressed) { [NetcattyDragAcceptance]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero) }
  if ($control) { [NetcattyDragAcceptance]::keybd_event(17, 0, 2, [UIntPtr]::Zero) }
  if ($elevatedFixtureZOrder) {
    [void][NetcattyDragAcceptance]::SetWindowPos($source, [IntPtr](-2), 0, 0, 0, 0, 19)
  }
  if ($explorer) { $explorer.Quit() }
}
