param([Alias('-output','o')][string]$Output = 'rules')
$ErrorActionPreference = 'Stop'
$commit = '8b7549438a0fcd7d7c925b1d7fc0351402774eb6'
$files = @{
  'geoip/cn.mrs' = '4eb1cd9f0d95c3fafd0dedf9f4b8b8307b4c4a965d332ad72217f4ad2778c247'
  'geoip/private.mrs' = '65027bee3076ec49024935c0eb9e4b85a447687db384d4b8d2763b6c2566ec1f'
  'geosite/cn.mrs' = '85e0713db039749e60644a20be14c02aef650b97178bde7a0625be16c324822e'
  'geosite/geolocation-!cn.mrs' = '543d264e533f473d420c832521abb278b88cde7052aca96b81b32bae5f4ae148'
  'geosite/private.mrs' = 'df452ab1bfb572f366f00001fa4525f16f137dc670aed2c60af0100dc397d3ec'
}
$tmp = Join-Path $Output ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
  foreach ($file in $files.Keys) {
    $target = Join-Path $tmp ($file.Replace('/', '-'))
    curl.exe --noproxy '*' --proto '=https' --proto-redir '=https' -fsSL --retry 3 --max-time 120 "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/$commit/geo/$file" -o $target
    if ($LASTEXITCODE -ne 0 -or (Get-FileHash -Algorithm SHA256 $target).Hash -ne $files[$file]) {
      throw "Download or SHA-256 failure: $file"
    }
  }
  Move-Item -Force -Path (Join-Path $tmp '*.mrs') -Destination $Output
  Write-Output "Verified meta-rules-dat $commit"
} finally {
  Remove-Item -Recurse -Force $tmp
}
