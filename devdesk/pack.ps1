$ErrorActionPreference = "Stop"

$root = "D:\code\mys-desk\devdesk"
$rel = Join-Path $root "release"
$stage = Join-Path $env:TEMP "devdesk_pack"

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force -Confirm:$false }

$inner = Join-Path $stage "研发效能台"
New-Item -ItemType Directory -Path $inner -Force | Out-Null

Copy-Item (Join-Path $rel "devdesk.exe") (Join-Path $inner "研发效能台.exe")
Copy-Item (Join-Path $rel "WebView2Loader.dll") (Join-Path $inner "WebView2Loader.dll")
Copy-Item (Join-Path $root "说明.txt") (Join-Path $inner "说明.txt")

$zip = Join-Path $rel "研发效能台-v0.2.0.zip"
if (Test-Path $zip) { Remove-Item $zip -Force -Confirm:$false }

Compress-Archive -Path $inner -DestinationPath $zip -CompressionLevel Optimal

Remove-Item $stage -Recurse -Force -Confirm:$false

$z = Get-Item $zip
Write-Output ("ZIP: " + $z.FullName)
Write-Output ("SIZE: " + [math]::Round($z.Length / 1KB, 1) + " KB")
