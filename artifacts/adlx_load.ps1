param([int]$Seconds = 12, [int]$Count = 24, [double]$Radius = 120, [int]$W = 1500, [int]$H = 880)
# Throwaway bounded GPU load for the ADLX feasibility probe (NOT shipped tooling).
# Small borderless WPF window with blurred, animated ellipses -> real GPU (milcore/D3D)
# work in a screen corner, auto-closes after $Seconds. Watchdog kills it if needed.
Add-Type -AssemblyName PresentationFramework
Add-Type -AssemblyName PresentationCore
Add-Type -AssemblyName WindowsBase

$w = [System.Windows.Window]::new()
$w.Width = $W
$w.Height = $H
$w.WindowStyle = 'None'
$w.Topmost = $true
$w.ShowInTaskbar = $false
$w.ResizeMode = 'NoResize'
$w.Left = [double](([System.Windows.SystemParameters]::PrimaryScreenWidth - $W) / 2)
$w.Top = [double](([System.Windows.SystemParameters]::PrimaryScreenHeight - $H) / 2)
$w.Background = [System.Windows.Media.Brushes]::Black
$w.Title = 'adlx-load-probe'

$canvas = [System.Windows.Controls.Canvas]::new()
for ($i = 0; $i -lt $Count; $i++) {
    $e = [System.Windows.Shapes.Ellipse]::new()
    $e.Width = 420
    $e.Height = 420
    $e.Fill = [System.Windows.Media.Brushes]::DodgerBlue
    $be = [System.Windows.Media.Effects.BlurEffect]::new()
    $be.Radius = $Radius
    $e.Effect = $be
    [System.Windows.Controls.Canvas]::SetLeft($e, [double](($i * 53) % ($W - 200)))
    [System.Windows.Controls.Canvas]::SetTop($e, [double](($i * 71) % ($H - 160)))

    $rot = [System.Windows.Media.RotateTransform]::new()
    $rot.CenterX = 210
    $rot.CenterY = 210
    $e.RenderTransform = $rot
    $ra = [System.Windows.Media.Animation.DoubleAnimation]::new(0.0, 360.0, [TimeSpan]::FromMilliseconds(900))
    $ra.RepeatBehavior = [System.Windows.Media.Animation.RepeatBehavior]::Forever
    $rot.BeginAnimation([System.Windows.Media.RotateTransform]::AngleProperty, $ra)

    $ma = [System.Windows.Media.Animation.DoubleAnimation]::new(0.0, 260.0, [TimeSpan]::FromMilliseconds(650 + $i * 80))
    $ma.AutoReverse = $true
    $ma.RepeatBehavior = [System.Windows.Media.Animation.RepeatBehavior]::Forever
    $e.BeginAnimation([System.Windows.Controls.Canvas]::LeftProperty, $ma)

    $na = [System.Windows.Media.Animation.DoubleAnimation]::new(0.0, 200.0, [TimeSpan]::FromMilliseconds(520 + $i * 110))
    $na.AutoReverse = $true
    $na.RepeatBehavior = [System.Windows.Media.Animation.RepeatBehavior]::Forever
    $e.BeginAnimation([System.Windows.Controls.Canvas]::TopProperty, $na)

    [void]$canvas.Children.Add($e)
}
$w.Content = $canvas

$timer = [System.Windows.Threading.DispatcherTimer]::new()
$timer.Interval = [TimeSpan]::FromSeconds($Seconds)
$timer.Add_Tick({ $w.Close() })
$timer.Start()

Write-Output "load window up for $Seconds s at $($w.Left),$($w.Top)"
[void]$w.ShowDialog()
Write-Output 'load window closed'
