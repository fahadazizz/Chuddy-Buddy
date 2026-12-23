Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$f = New-Object System.Windows.Forms.Form
$f.Text = 'Buddy WinForms test'
$f.Size = New-Object System.Drawing.Size(560, 460)
$f.StartPosition = 'Manual'; $f.Location = New-Object System.Drawing.Point(60, 40)
function Add($c, $x, $y, $w, $h) { $c.Location = New-Object System.Drawing.Point($x, $y); $c.Size = New-Object System.Drawing.Size($w, $h); $f.Controls.Add($c); $c }
$l = Add (New-Object System.Windows.Forms.Label) 20 15 300 22; $l.Text = 'Invoice total: 1,284.50'
$l = Add (New-Object System.Windows.Forms.Label) 20 50 110 22; $l.Text = 'Customer name:'
$t = Add (New-Object System.Windows.Forms.TextBox) 140 48 220 24; $t.Text = 'Ada Lovelace'
$l = Add (New-Object System.Windows.Forms.Label) 20 85 110 22; $l.Text = 'PIN:'
$p = Add (New-Object System.Windows.Forms.TextBox) 140 83 220 24; $p.UseSystemPasswordChar = $true; $p.Text = 'secret42'
$c = Add (New-Object System.Windows.Forms.CheckBox) 20 120 200 24; $c.Text = 'Express shipping'
$cb = Add (New-Object System.Windows.Forms.ComboBox) 240 120 160 24; $cb.DropDownStyle = 'DropDownList'; [void]$cb.Items.AddRange(@('Karachi','Lahore','Islamabad')); $cb.SelectedIndex = 1
$b = Add (New-Object System.Windows.Forms.Button) 20 160 110 30; $b.Text = 'Save draft'
$b = Add (New-Object System.Windows.Forms.Button) 140 160 110 30; $b.Text = 'Send'
$dt = New-Object System.Data.DataTable
[void]$dt.Columns.Add('Item'); [void]$dt.Columns.Add('Qty'); [void]$dt.Columns.Add('Price')
[void]$dt.Rows.Add('Blue pen','12','3.40'); [void]$dt.Rows.Add('Notebook A5','3','7.25'); [void]$dt.Rows.Add('Stapler','1','15.00')
$g = Add (New-Object System.Windows.Forms.DataGridView) 20 205 500 180; $g.ReadOnly = $true; $g.AllowUserToAddRows = $false; $g.DataSource = $dt
[void]$f.ShowDialog()
