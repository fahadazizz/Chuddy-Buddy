Add-Type -AssemblyName PresentationFramework
[xml]$x = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" Title="Buddy WPF test" Width="560" Height="460" Left="60" Top="40" WindowStartupLocation="Manual">
  <StackPanel Margin="16">
    <TextBlock Text="Invoice total: 1,284.50" FontSize="14" Margin="0,0,0,10"/>
    <StackPanel Orientation="Horizontal" Margin="0,0,0,8">
      <Label Content="Customer _name:" Target="{Binding ElementName=Customer}" Width="120"/>
      <TextBox Name="Customer" Text="Ada Lovelace" Width="220"/>
    </StackPanel>
    <StackPanel Orientation="Horizontal" Margin="0,0,0,8">
      <Label Content="_PIN:" Target="{Binding ElementName=Pin}" Width="120"/>
      <PasswordBox Name="Pin" Password="secret42" Width="220"/>
    </StackPanel>
    <StackPanel Orientation="Horizontal" Margin="0,0,0,8">
      <CheckBox Content="Express shipping" Margin="0,0,20,0"/>
      <ComboBox Width="160" SelectedIndex="1"><ComboBoxItem>Karachi</ComboBoxItem><ComboBoxItem>Lahore</ComboBoxItem><ComboBoxItem>Islamabad</ComboBoxItem></ComboBox>
    </StackPanel>
    <StackPanel Orientation="Horizontal" Margin="0,0,0,10">
      <Button Content="Save draft" Width="110" Margin="0,0,10,0"/>
      <Button Content="Send" Width="110"/>
    </StackPanel>
    <DataGrid Name="Grid" Height="150" IsReadOnly="True" AutoGenerateColumns="True"/>
  </StackPanel>
</Window>
'@
$w = [Windows.Markup.XamlReader]::Load((New-Object System.Xml.XmlNodeReader $x))
$dt = New-Object System.Data.DataTable
[void]$dt.Columns.Add('Item'); [void]$dt.Columns.Add('Qty'); [void]$dt.Columns.Add('Price')
[void]$dt.Rows.Add('Blue pen','12','3.40'); [void]$dt.Rows.Add('Notebook A5','3','7.25'); [void]$dt.Rows.Add('Stapler','1','15.00')
$w.FindName('Grid').ItemsSource = $dt.DefaultView
[void]$w.ShowDialog()
