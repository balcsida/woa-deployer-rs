# Helpers for driving the window from outside and photographing it.
#
# Controls are operated with the messages they exchange with their window
# when a user operates them. (UI Automation from this PowerShell reports
# every standard control of every program, Character Map included, as a
# bare pane, so it is only used for reading the text of dialogs.)

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class Native {
    public struct RECT { public int Left, Top, Right, Bottom; }
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, EnumProc proc, IntPtr lparam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SendText(IntPtr hwnd, uint msg, IntPtr w, string l);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hwnd, uint which);
}
"@
[Native]::SetProcessDPIAware() | Out-Null

$AE = [System.Windows.Automation.AutomationElement]
$Tree = [System.Windows.Automation.TreeScope]

function Get-WindowInfo([IntPtr]$Handle) {
    $title = New-Object System.Text.StringBuilder 512
    $class = New-Object System.Text.StringBuilder 256
    [Native]::GetWindowTextW($Handle, $title, 512) | Out-Null
    [Native]::GetClassNameW($Handle, $class, 256) | Out-Null
    return [pscustomobject]@{ Handle = $Handle; Class = $class.ToString(); Title = $title.ToString(); Id = [Native]::GetDlgCtrlID($Handle) }
}

# Every visible top-level window of a process.
function Get-Windows([int]$ProcessId) {
    $found = New-Object System.Collections.ArrayList
    $callback = [Native+EnumProc] {
        param($hwnd, $lparam)
        $owner = 0
        [Native]::GetWindowThreadProcessId($hwnd, [ref]$owner) | Out-Null
        if ($owner -eq $ProcessId -and [Native]::IsWindowVisible($hwnd)) { $found.Add((Get-WindowInfo $hwnd)) | Out-Null }
        return $true
    }
    [Native]::EnumWindows($callback, [IntPtr]::Zero) | Out-Null
    return $found
}

# Every control inside a window, however deep.
function Get-Children([IntPtr]$Parent) {
    $found = New-Object System.Collections.ArrayList
    $callback = [Native+EnumProc] { param($hwnd, $lparam) $found.Add((Get-WindowInfo $hwnd)) | Out-Null; return $true }
    [Native]::EnumChildWindows($Parent, $callback, [IntPtr]::Zero) | Out-Null
    return $found
}

# Wait for a window of the process with the given class to show up.
function Wait-Window([int]$ProcessId, [string]$Class, [int]$Seconds = 15, [IntPtr]$Not = [IntPtr]::Zero) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        $window = Get-Windows $ProcessId | Where-Object { $_.Class -eq $Class -and $_.Handle -ne $Not } | Select-Object -First 1
        if ($window) { return $window }
        Start-Sleep -Milliseconds 100
    }
    throw "no window of class $Class appeared within $Seconds s; windows: $((Get-Windows $ProcessId | ForEach-Object { $_.Class + ' ' + $_.Title }) -join '; ')"
}

# Photograph one window, whatever is in front of it.
function Save-Window([IntPtr]$Handle, [string]$Path) {
    $rect = New-Object Native+RECT
    [Native]::GetWindowRect($Handle, [ref]$rect) | Out-Null
    $bitmap = New-Object System.Drawing.Bitmap ($rect.Right - $rect.Left), ($rect.Bottom - $rect.Top)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $dc = $graphics.GetHdc()
    [Native]::PrintWindow($Handle, $dc, 2) | Out-Null
    $graphics.ReleaseHdc($dc)
    $graphics.Dispose()
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
}

function Get-ControlHandle([IntPtr]$Window, [int]$Id) {
    $handle = [Native]::GetDlgItem($Window, $Id)
    if ($handle -eq [IntPtr]::Zero) { throw "the window has no control $Id" }
    return $handle
}

function Get-HandleText([IntPtr]$Handle) {
    $length = [int][Native]::SendMessageW($Handle, 0x000E, [IntPtr]::Zero, [IntPtr]::Zero)
    $buffer = [System.Runtime.InteropServices.Marshal]::AllocHGlobal(($length + 1) * 2)
    try {
        [Native]::SendMessageW($Handle, 0x000D, [IntPtr]($length + 1), $buffer) | Out-Null
        return [System.Runtime.InteropServices.Marshal]::PtrToStringUni($buffer)
    } finally { [System.Runtime.InteropServices.Marshal]::FreeHGlobal($buffer) }
}

function Get-ControlText([IntPtr]$Window, [int]$Id) { return Get-HandleText (Get-ControlHandle $Window $Id) }

function Test-ControlEnabled([IntPtr]$Window, [int]$Id) { return [Native]::IsWindowEnabled((Get-ControlHandle $Window $Id)) }

# Press a button: what the button tells its window when it is clicked. It is
# posted, not sent, so that a dialog the click opens does not hold us up.
function Invoke-Button([IntPtr]$Window, [int]$Id) {
    $handle = Get-ControlHandle $Window $Id
    if (-not [Native]::IsWindowEnabled($handle)) { throw "button $Id is disabled" }
    # A user cannot reach a window that has a dialog open in front of it.
    if (-not [Native]::IsWindowEnabled($Window)) { throw "button $Id cannot be pressed: a dialog is open" }
    [Native]::PostMessageW($Window, 0x0111, [IntPtr]($Id -band 0xFFFF), $handle) | Out-Null
}

function Set-CheckBox([IntPtr]$Window, [int]$Id, [bool]$On) {
    [Native]::SendMessageW((Get-ControlHandle $Window $Id), 0x00F1, [IntPtr][int]$On, [IntPtr]::Zero) | Out-Null
}

# Replace the text of a text box.
function Set-Text([IntPtr]$Window, [int]$Id, [string]$Text) {
    [Native]::SendText((Get-ControlHandle $Window $Id), 0x000C, [IntPtr]::Zero, $Text) | Out-Null
}

# Move a slider to a position and tell the window, as dragging it does.
function Set-Slider([IntPtr]$Window, [int]$Id, [int]$Position) {
    $handle = Get-ControlHandle $Window $Id
    [Native]::SendMessageW($handle, 0x0405, [IntPtr]1, [IntPtr]$Position) | Out-Null
    [Native]::SendMessageW($Window, 0x0114, [IntPtr]8, $handle) | Out-Null
}

# The items of a drop-down list.
function Get-ListItems([IntPtr]$Window, [int]$Id) {
    $handle = Get-ControlHandle $Window $Id
    $count = [int][Native]::SendMessageW($handle, 0x0146, [IntPtr]::Zero, [IntPtr]::Zero)
    $items = @()
    for ($i = 0; $i -lt $count; $i++) {
        $length = [int][Native]::SendMessageW($handle, 0x0149, [IntPtr]$i, [IntPtr]::Zero)
        $buffer = [System.Runtime.InteropServices.Marshal]::AllocHGlobal(($length + 1) * 2)
        try {
            [Native]::SendMessageW($handle, 0x0148, [IntPtr]$i, $buffer) | Out-Null
            $items += [System.Runtime.InteropServices.Marshal]::PtrToStringUni($buffer)
        } finally { [System.Runtime.InteropServices.Marshal]::FreeHGlobal($buffer) }
    }
    return ,$items
}

# Choose the item of a drop-down list whose text contains $Like, and tell the
# window about it as the list itself does when the user picks an item.
function Select-ListItem([IntPtr]$Window, [int]$Id, [string]$Like) {
    $handle = Get-ControlHandle $Window $Id
    $items = Get-ListItems $Window $Id
    $index = -1
    for ($i = 0; $i -lt $items.Count; $i++) { if ($items[$i] -like "*$Like*") { $index = $i; break } }
    if ($index -lt 0) { throw "list $Id has no item like '$Like'; it has: $($items -join ' | ')" }
    [Native]::SendMessageW($handle, 0x014E, [IntPtr]$index, [IntPtr]::Zero) | Out-Null
    [Native]::SendMessageW($Window, 0x0111, [IntPtr](($Id -band 0xFFFF) -bor (1 -shl 16)), $handle) | Out-Null
    Start-Sleep -Milliseconds 150
    return $items[$index]
}

# The lines of a list that shows all its lines at once.
function Get-ListLines([IntPtr]$Window, [int]$Id) {
    $handle = Get-ControlHandle $Window $Id
    $count = [int][Native]::SendMessageW($handle, 0x018B, [IntPtr]::Zero, [IntPtr]::Zero)
    $lines = @()
    for ($i = 0; $i -lt $count; $i++) {
        $length = [int][Native]::SendMessageW($handle, 0x018A, [IntPtr]$i, [IntPtr]::Zero)
        $buffer = [System.Runtime.InteropServices.Marshal]::AllocHGlobal(($length + 1) * 2)
        try {
            [Native]::SendMessageW($handle, 0x0189, [IntPtr]$i, $buffer) | Out-Null
            $lines += [System.Runtime.InteropServices.Marshal]::PtrToStringUni($buffer)
        } finally { [System.Runtime.InteropServices.Marshal]::FreeHGlobal($buffer) }
    }
    return ,$lines
}

# The line of such a list that is selected, or nothing.
function Get-SelectedLine([IntPtr]$Window, [int]$Id) {
    $index = [int][Native]::SendMessageW((Get-ControlHandle $Window $Id), 0x0188, [IntPtr]::Zero, [IntPtr]::Zero)
    if ($index -lt 0) { return '' }
    return (Get-ListLines $Window $Id)[$index]
}

# Choose the line of such a list whose text contains $Like, and tell the
# window about it as the list itself does when the user clicks a line.
function Select-ListLine([IntPtr]$Window, [int]$Id, [string]$Like) {
    $handle = Get-ControlHandle $Window $Id
    $lines = Get-ListLines $Window $Id
    $index = -1
    for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -like "*$Like*") { $index = $i; break } }
    if ($index -lt 0) { throw "list $Id has no line like '$Like'; it has: $($lines -join ' | ')" }
    [Native]::SendMessageW($handle, 0x0186, [IntPtr]$index, [IntPtr]::Zero) | Out-Null
    [Native]::SendMessageW($Window, 0x0111, [IntPtr](($Id -band 0xFFFF) -bor (1 -shl 16)), $handle) | Out-Null
    Start-Sleep -Milliseconds 150
    return $lines[$index]
}

# The selected item of a drop-down list, which it reports as its text.
function Get-Selected([IntPtr]$Window, [int]$Id) { return Get-ControlText $Window $Id }

# Wait until the text of a control matches a pattern; returns the text.
function Wait-Text([IntPtr]$Window, [int]$Id, [string]$Pattern, [int]$Seconds = 30) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        $text = Get-ControlText $Window $Id
        if ($text -match $Pattern) { return $text }
        Start-Sleep -Milliseconds 100
    }
    throw "control $Id never showed /$Pattern/ within $Seconds s; it shows: $(Get-ControlText $Window $Id)"
}

# All the text a dialog shows, through UI Automation, which task dialogs support.
function Get-DialogText([IntPtr]$Dialog) {
    $root = $AE::FromHandle($Dialog)
    $all = $root.FindAll($Tree::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    return ($all | ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -Unique) -join "`n"
}

# Press a button of a task dialog or message box by its identifier
# (2 is Cancel, 1 OK, 6 Yes, 7 No; the window's own "go ahead" button is 100),
# and wait for the dialog to go away.
function Invoke-DialogButton([IntPtr]$Dialog, [int]$Id) {
    $children = Get-Children $Dialog
    if (@($children | Where-Object { $_.Class -eq 'DirectUIHWND' }).Count -gt 0) {
        [Native]::PostMessageW($Dialog, 0x0466, [IntPtr]$Id, [IntPtr]::Zero) | Out-Null   # TDM_CLICK_BUTTON
    } else {
        $buttons = @($children | Where-Object { $_.Class -eq 'Button' })
        $button = $buttons | Where-Object { $_.Id -eq $Id } | Select-Object -First 1
        # The only button of a message box answers to Escape as well, and may
        # carry the identifier of Cancel whatever its label says.
        if (-not $button -and $buttons.Count -eq 1) { $button = $buttons[0] }
        if (-not $button) { throw "the dialog has no button $Id" }
        [Native]::PostMessageW($Dialog, 0x0111, [IntPtr]$button.Id, $button.Handle) | Out-Null
    }
    $deadline = (Get-Date).AddSeconds(5)
    while ([Native]::IsWindow($Dialog)) {
        if ((Get-Date) -gt $deadline) { throw "the dialog did not close" }
        Start-Sleep -Milliseconds 50
    }
}

# Close a program's window politely, then insist.
function Stop-Program($Process) {
    if (-not $Process.HasExited) {
        $Process.CloseMainWindow() | Out-Null
        if (-not $Process.WaitForExit(3000)) { $Process.Kill() }
    }
}

# Tell the window that a text box lost the focus, as tabbing out of it does.
function Send-FocusLost([IntPtr]$Window, [int]$Id) {
    $handle = Get-ControlHandle $Window $Id
    [Native]::SendMessageW($Window, 0x0111, [IntPtr](($Id -band 0xFFFF) -bor (0x0200 -shl 16)), $handle) | Out-Null
    Start-Sleep -Milliseconds 150
}

# Wait for a condition; returns whether it came true in time.
function Wait-Until([scriptblock]$Condition, [int]$Seconds = 15) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return $false
}
