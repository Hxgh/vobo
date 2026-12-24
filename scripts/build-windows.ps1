param([switch]$Debug,[switch]$SkipInstall,[string]$OutDir='dist')
$ErrorActionPreference='Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
$bin='apps/desk/src-tauri/binaries/mihomo-x86_64-pc-windows-msvc.exe'
if (!(Test-Path $bin)) {
  & ./scripts/fetch-mihomo.ps1 -Platform windows-amd64 -Output $bin
}
bash scripts/fetch-rules.sh --output apps/desk/src-tauri/rules
if ($LASTEXITCODE) { exit $LASTEXITCODE }
if (!$SkipInstall) {
  pnpm -C apps/desk install --frozen-lockfile
  if ($LASTEXITCODE) { exit $LASTEXITCODE }
}
$target='x86_64-pc-windows-msvc'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-cpu=x86-64-v2'
$build=@('build','--target',$target,'--bundles','nsis')
$profileName='release'
if ($Debug) { $build+='--debug'; $profileName='debug' }
pnpm -C apps/desk exec tauri @build
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$installer=Get-ChildItem "apps/desk/src-tauri/target/$target/$profileName/bundle/nsis" -Filter '*-setup.exe'
if (!$installer) { throw 'Missing NSIS installer' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$installer | Copy-Item -Destination $OutDir -Force
