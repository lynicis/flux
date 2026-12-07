$ErrorActionPreference = 'Stop'

$toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
$version = '__VERSION__'
$url = "https://github.com/lynicis/flux/releases/download/v$version/flux-$version-x86_64-pc-windows-msvc.zip"

Install-ChocolateyZipPackage `
  -PackageName 'flux-cli' `
  -Url $url `
  -UnzipLocation $toolsDir `
  -Checksum '__SHA256_WINDOWS__' `
  -ChecksumType 'sha256'
