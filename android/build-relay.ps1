# Requires Rust stable, cargo-ndk and the Android NDK (r28 or newer).
# Install targets with rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
[CmdletBinding()]
param(
    [ValidateSet('arm64-v8a', 'armeabi-v7a', 'x86_64')]
    [string[]]$Abi = @('arm64-v8a', 'armeabi-v7a', 'x86_64'),
    [switch]$Offline,
    [switch]$Native
)

$ErrorActionPreference = 'Stop'
$ndk = $env:ANDROID_NDK_HOME
if (-not $ndk) { $ndk = $env:ANDROID_NDK_ROOT }
if (-not $ndk) {
    $sdk = $env:ANDROID_HOME
    if (-not $sdk) { $sdk = $env:ANDROID_SDK_ROOT }
    if (-not $sdk) { $sdk = Join-Path $env:LOCALAPPDATA 'Android/Sdk' }
    $installed = Get-ChildItem -LiteralPath (Join-Path $sdk 'ndk') -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
    if (-not $installed) { throw 'Install the Android NDK or set ANDROID_NDK_HOME.' }
    $ndk = $installed.FullName
}

$out = if ($Native) { Join-Path $PSScriptRoot 'app/build/native/generated/nativeJni' }
       else { Join-Path $PSScriptRoot 'app/build/generated/relayJni' }
$previousNdk = $env:ANDROID_NDK_HOME
Push-Location (Join-Path $PSScriptRoot 'relay')
try {
    $env:ANDROID_NDK_HOME = $ndk
    # The shared release helper supplies Android's CPU and page-alignment flags.
    $arguments = @('-P', '30', '-o', $out)
    foreach ($arch in $Abi) { $arguments += @('-t', $arch) }
    $arguments += @('build', '--release', '--locked')
    if ($Native) { $arguments += '--no-default-features' }
    else { $arguments += @('--features', 'legacy') }
    if ($Offline) { $arguments += '--offline' }
    & python -B (Join-Path $PSScriptRoot '../tools/native_build.py') @arguments
    if ($LASTEXITCODE -ne 0) { throw 'Could not build Android relay.' }
    foreach ($arch in $Abi) {
        $library = Join-Path $out "$arch/libhurelay.so"
        if (-not (Test-Path -LiteralPath $library -PathType Leaf)) {
            throw "Missing relay library for $arch."
        }
    }
}
finally {
    Pop-Location
    $env:ANDROID_NDK_HOME = $previousNdk
}
