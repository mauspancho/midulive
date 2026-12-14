#!/usr/bin/env pwsh
<#
.SYNOPSIS
Compila Midulive en release y genera dist\Midulive-<version>-windows-x64-setup.exe.

.DESCRIPTION
Usa el toolchain GNU (x86_64-pc-windows-gnu) y MinGW-w64, el mismo con el que
se verifico el port. El instalador es por usuario (no pide UAC) e incluye el
.exe, WebView2Loader.dll y las licencias.

.PARAMETER SkipBuild
Reutiliza el binario release ya compilado.

.PARAMETER Install
Ejecuta el instalador al terminar, en modo silencioso y por usuario.

.EXAMPLE
.\scripts\bundle-windows.ps1

.EXAMPLE
.\scripts\bundle-windows.ps1 -Install
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$Install,
    [string]$FxcPath
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$target = 'x86_64-pc-windows-gnu'
$toolchain = 'stable-x86_64-pc-windows-gnu'

# MinGW (gcc/windres) suele venir de WinLibs via winget y no esta en PATH.
$mingw = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Directory `
        -Filter 'BrechtSanders.WinLibs.POSIX.UCRT_*' -ErrorAction SilentlyContinue |
    ForEach-Object { Join-Path $_.FullName 'mingw64\bin' } |
    Where-Object { Test-Path (Join-Path $_ 'windres.exe') } |
    Select-Object -First 1
if ($mingw) { $env:PATH = "$mingw;$env:PATH" }
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

if (-not (Get-Command windres.exe -ErrorAction SilentlyContinue)) {
    Write-Warning 'windres.exe no esta en PATH: el .exe se generara sin icono.'
}

# gpui-pre-windows compila sus shaders con fxc.exe (Windows SDK). Si no esta en
# PATH, se busca en el SDK o en la copia local de BuildTools.
$fxcCandidates = @()
if ($FxcPath) { $fxcCandidates += $FxcPath }
if ($env:GPUI_FXC_PATH) { $fxcCandidates += $env:GPUI_FXC_PATH }
$fxcCommand = Get-Command fxc.exe -ErrorAction SilentlyContinue
if ($fxcCommand) { $fxcCandidates += $fxcCommand.Source }
$fxcCandidates += (Join-Path $env:LOCALAPPDATA 'Midulive\BuildTools\fxc\fxc.exe')
$sdkBins = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Directory -ErrorAction SilentlyContinue
foreach ($bin in $sdkBins) { $fxcCandidates += (Join-Path $bin.FullName 'x64\fxc.exe') }
$fxc = $fxcCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $fxc) {
    throw 'No se encontro fxc.exe. Instala el Windows SDK o pasa -FxcPath <ruta a fxc.exe>.'
}
$env:GPUI_FXC_PATH = $fxc
Write-Host "fxc: $fxc"

$versionMatch = Select-String -Path 'Cargo.toml' -Pattern '^version = "(.+)"' | Select-Object -First 1
if (-not $versionMatch) { throw 'No se pudo leer la version de Cargo.toml' }
$version = $versionMatch.Matches[0].Groups[1].Value

if (-not $SkipBuild) {
    Write-Host "Compilando Midulive $version ($target)..." -ForegroundColor Cyan
    & rustup run $toolchain cargo build --release -p midulive --target $target
    if ($LASTEXITCODE -ne 0) { throw "La compilacion fallo (exit $LASTEXITCODE)" }
}

$exe = Join-Path $root "target\$target\release\midulive.exe"
if (-not (Test-Path $exe)) { throw "No existe $exe. Ejecuta sin -SkipBuild." }

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    throw 'Inno Setup 6 no encontrado. Instalalo con: winget install --id JRSoftware.InnoSetup --scope user'
}

$iss = Join-Path $PSScriptRoot 'windows\midulive.iss'
Write-Host "Generando instalador con $iscc..." -ForegroundColor Cyan
& $iscc "/DMyAppVersion=$version" $iss
if ($LASTEXITCODE -ne 0) { throw "ISCC fallo (exit $LASTEXITCODE)" }

$setup = Join-Path $root "dist\Midulive-$version-windows-x64-setup.exe"
if (-not (Test-Path $setup)) { throw "No se genero $setup" }
Write-Host "Instalador: $setup" -ForegroundColor Green

if ($Install) {
    Write-Host 'Instalando (por usuario, sin UAC)...' -ForegroundColor Cyan
    $installArgs = @('/VERYSILENT', '/NORESTART', '/CLOSEAPPLICATIONS')
    $proc = Start-Process -FilePath $setup -ArgumentList $installArgs -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "El instalador fallo (exit $($proc.ExitCode))" }
    Write-Host 'Instalado. Abre Midulive desde el menu Inicio.' -ForegroundColor Green
}
