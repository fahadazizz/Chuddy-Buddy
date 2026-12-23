# A WinForms app that hangs its own UI thread for 8 s whenever the file named
# by $args[0] appears (the test creates it), like a real app stuck in work.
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
