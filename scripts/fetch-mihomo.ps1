param(
  [Alias('-platform')][ValidateSet('darwin-arm64','linux-amd64','linux-arm64','windows-amd64')][string]$Platform = 'windows-amd64',
  [Alias('-output','o')][string]$Output,
  [Alias('-verify-only','verify-only')][switch]$VerifyOnly
)
$ErrorActionPreference = 'Stop'
$version = 'v1.19.35'
$manifest = @{
 'darwin-arm64' = @('darwin-arm64','82964a173f0c8741e22cf361dd9b78da1e8840c02ec0a1af6b5aa849a684aed7')
 'linux-amd64' = @('linux-amd64-v1','9380a643f794c115f4ac25ee6a78267e88992290222dea2b3e3523ae5e622ccb')
 'linux-arm64' = @('linux-arm64','c905e5b269be631c0b0335ea23e26693d168f01ffc6bedcd818f6e7fa86fcf94')
 'windows-amd64' = @('windows-amd64-v2','51fbb44fc87c9a2f0f39b2734525114599120e9b2a0c604b921dc26a1c041186')
}
$asset,$sha = $manifest[$Platform]
$zip = $Platform -eq 'windows-amd64'
$ext = if ($zip) { 'zip' } else { 'gz' }
if (!$Output) { $Output = if ($zip) { 'mihomo.exe' } else { 'mihomo' } }
$Output = [IO.Path]::GetFullPath($Output)
$tmp = Join-Path (Split-Path $Output) ([guid]::NewGuid().ToString())
New-Item -Type Directory -Path $tmp -Force | Out-Null
try {
  $archive = Join-Path $tmp "archive.$ext"
  Invoke-WebRequest -UseBasicParsing "https://github.com/MetaCubeX/mihomo/releases/download/$version/mihomo-$asset-$version.$ext" -OutFile $archive
  if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne $sha) { throw 'SHA-256 mismatch' }
  if ($zip) {
    Expand-Archive $archive $tmp -Force
    $bin = (Get-ChildItem $tmp -Filter '*.exe' -File | Select-Object -First 1).FullName
  } else {
    $bin = Join-Path $tmp 'mihomo'
    $inputFile = [IO.File]::OpenRead($archive)
    try {
      $gz = [IO.Compression.GZipStream]::new($inputFile,[IO.Compression.CompressionMode]::Decompress)
      $file = [IO.File]::Create($bin)
      try { $gz.CopyTo($file) } finally { $file.Dispose(); $gz.Dispose() }
    } finally { $inputFile.Dispose() }
  }
  if ($VerifyOnly) {
    if ((Get-FileHash $bin).Hash -ne (Get-FileHash $Output).Hash) { throw 'Binary mismatch' }
  } else {
    if (!$zip -and ($IsLinux -or $IsMacOS)) { chmod 755 $bin }
    Move-Item $bin $Output -Force
  }
  Write-Output "Verified mihomo $version ($Platform)"
} finally { Remove-Item -Recurse -Force $tmp }
