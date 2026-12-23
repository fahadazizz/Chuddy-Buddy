# A WinForms app that hangs its own UI thread for 8 s whenever the file named
# by $args[0] appears (the test creates it), like a real app stuck in work.
# Approve hangs it for 15 s, then counts the press ("Approved 1"), like an
# app that freezes doing what it was asked: a second press would show as 2.
param([string]$flag)
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object System.Windows.Forms.Form
$f.Text = 'Buddy hung app test'
$f.Size = New-Object System.Drawing.Size(480, 260)
$l = New-Object System.Windows.Forms.Label
$l.Text = 'Order total 4821 is due on Friday'
$l.AutoSize = $true
$l.Location = New-Object System.Drawing.Point(20, 20)
$f.Controls.Add($l)
$b = New-Object System.Windows.Forms.Button
$b.Text = 'Approve'
$b.Location = New-Object System.Drawing.Point(20, 60)
$f.Controls.Add($b)
$script:presses = 0
$b.Add_Click({
    $script:presses++
    $end = [DateTime]::UtcNow.AddSeconds(15)
    while ([DateTime]::UtcNow -lt $end) { }
    $l.Text = "Approved $script:presses"
})
# Save is busy for 3 s, then shows "Saved N": a short wait, not a hang.
$s = New-Object System.Windows.Forms.Button
$s.Text = 'Save'
$s.Location = New-Object System.Drawing.Point(120, 60)
$f.Controls.Add($s)
$script:saves = 0
$s.Add_Click({
    $script:saves++
    $end = [DateTime]::UtcNow.AddSeconds(3)
    while ([DateTime]::UtcNow -lt $end) { }
    $l.Text = "Saved $script:saves"
})
$n = New-Object System.Windows.Forms.TextBox
$n.Location = New-Object System.Drawing.Point(20, 110)
$n.Width = 300
$n.AccessibleName = 'Note'
$f.Controls.Add($n)
$t = New-Object System.Windows.Forms.Timer
$t.Interval = 100
# A busy loop, not Start-Sleep: PowerShell's sleep keeps handling window
# messages on a UI thread, so the app would not really hang.
$t.Add_Tick({
    if (Test-Path $flag) {
        Remove-Item $flag
        $end = [DateTime]::UtcNow.AddSeconds(8)
        while ([DateTime]::UtcNow -lt $end) { }
    }
})
$t.Start()
[void]$f.ShowDialog()
