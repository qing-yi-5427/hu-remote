# Build the isolated Android preview without touching an installed app or release credentials.
# Prerequisites and test commands are in docs/native/android.md.
[CmdletBinding()]
param(
    [switch]$Offline,
    [string]$MakePackage,
    [string]$NasmPackage,
    [ValidateRange(1, 32)][int]$CodecJobs,
    [ValidateRange(1, 32)][int]$MaxWorkers,
    [switch]$ReuseAac,
    [switch]$PrepareOnly,
    [switch]$IncludeTests,
    [switch]$IncludeProbe,
    [switch]$IncludeObserver
)

$ErrorActionPreference = 'Stop'

function Confirm-BuildStep([string]$Step) {
    if ($LASTEXITCODE -ne 0) { throw "$Step failed (exit $LASTEXITCODE)." }
}

$originalPath = $env:Path
$originalSdk = $env:ANDROID_HOME
$originalUtf8 = $env:PYTHONUTF8
$originalCargoJobs = $env:CARGO_BUILD_JOBS
$originalRayon = $env:RAYON_NUM_THREADS
$originalJavaOptions = $env:JAVA_TOOL_OPTIONS
if ($MakePackage) { $MakePackage = (Resolve-Path -LiteralPath $MakePackage).Path }
if ($NasmPackage) { $NasmPackage = (Resolve-Path -LiteralPath $NasmPackage).Path }
if ($ReuseAac -and ($MakePackage -or $NasmPackage)) { throw 'Choose a codec rebuild or reuse.' }
Push-Location $PSScriptRoot
try {
    $env:PYTHONUTF8 = '1'
    $workerArgs = @()
    if ($MaxWorkers) {
        $env:CARGO_BUILD_JOBS = "$MaxWorkers"
        $env:RAYON_NUM_THREADS = "$MaxWorkers"
        $env:JAVA_TOOL_OPTIONS = "$originalJavaOptions -XX:ActiveProcessorCount=$MaxWorkers".Trim()
        $workerArgs = @("--max-workers=$MaxWorkers")
        if (-not $CodecJobs -or $CodecJobs -gt $MaxWorkers) { $CodecJobs = $MaxWorkers }
    }
    # Quoted PATH entries can break the Gradle batch wrapper.
    $env:Path = $env:Path.Replace([string][char]34, '')
    if (-not $env:ANDROID_HOME) {
        if ($env:ANDROID_SDK_ROOT) { $env:ANDROID_HOME = $env:ANDROID_SDK_ROOT }
        else { $env:ANDROID_HOME = Join-Path $env:LOCALAPPDATA 'Android/Sdk' }
    }
    $base = Join-Path $PSScriptRoot 'app/build/native'
    $libs = Join-Path $base 'generated/nativeJni'
    $companion = Join-Path $base 'outputs/hu-android-aac-source.zip'
    $apk = Join-Path $base 'outputs/apk/preview/app-preview.apk'
    & ./build-relay.ps1 -Native -Offline:$Offline
    Confirm-BuildStep 'Rust sessions'

    if ($ReuseAac) {
        foreach ($abi in 'arm64-v8a', 'armeabi-v7a', 'x86_64') {
            if (-not (Test-Path -LiteralPath (Join-Path $libs "$abi/libhuaac.so") -PathType Leaf)) {
                throw "Missing $abi decoder. Run once without -ReuseAac."
            }
        }
        if (-not (Test-Path -LiteralPath $companion -PathType Leaf)) {
            throw 'Missing AAC source companion. Run once without -ReuseAac.'
        }
    } else {
        $buildAac = @('-B', 'tools/build_aac.py', '--output', $libs, '--sources-zip', $companion,
                      '--work-parent', '.gradle/hu-aac')
        if ($MakePackage) { $buildAac += @('--make-package', $MakePackage) }
        if ($NasmPackage) { $buildAac += @('--nasm-package', $NasmPackage) }
        if ($CodecJobs) { $buildAac += @('--jobs', $CodecJobs) }
        if ($Offline) { $buildAac += '--offline' }
        & python @buildAac
        Confirm-BuildStep 'AAC-ELD library'
    }
    if ($IncludeTests) {
        & python -B tests/media-fixtures.py --resize
        Confirm-BuildStep 'HP resize test stream'
    }
    if ($IncludeProbe -or $IncludeTests) {
        & python -B tests/media-fixtures.py --tablet
        Confirm-BuildStep 'Local media samples'
    }
    if ($IncludeProbe) {
        & python -B tests/media-fixtures.py --uhd
        Confirm-BuildStep 'UHD media samples'
        & python -B tests/media-fixtures.py --hevc
        Confirm-BuildStep 'HEVC media samples'
        & python -B tests/media_colors.py
        Confirm-BuildStep 'Matrix and range media samples'
    } elseif ($IncludeTests) {
        & python -B tests/media-fixtures.py --hevc-p3
        Confirm-BuildStep 'HEVC lifecycle test sample'
    }
    # Both entry points use the same fixtures. The root build owns Gradle
    # and the release identity when only input preparation was requested.
    if ($PrepareOnly) { return }
    $gradle = @('--no-daemon', '--console=plain', '-PhuNative=true', ':app:noticeInputs', ':app:assemblePreview')
    if ($Offline) { $gradle += '--offline' }
    # AGP can clean the previous :app:packageDebug output when switching
    # variant roots. Stage each optional instrument before building the app.
    if ($IncludeProbe) {
        $probeBuild = @('--no-daemon', '--console=plain', '-PhuNative=true', '-PhuProbe=true', ':app:assembleDebug')
        if ($Offline) { $probeBuild += '--offline' }
        & ./gradlew.bat @workerArgs @probeBuild
        Confirm-BuildStep 'Offline diagnostics APK'
        Copy-Item -LiteralPath 'app/build/probe/outputs/apk/debug/app-debug.apk' `
            -Destination (Join-Path $base 'outputs/hu-offline-probe-debug.apk')
    }
    if ($IncludeObserver) {
        $observer = @('--no-daemon', '--console=plain', '-PhuNative=true', '-PhuObserve=true',
                      ':app:assembleDebugAndroidTest')
        if ($Offline) { $observer += '--offline' }
        & ./gradlew.bat @workerArgs @observer
        Confirm-BuildStep 'Read-only Android observer'
        Copy-Item -LiteralPath 'app/build/observe/outputs/apk/androidTest/debug/app-debug-androidTest.apk' `
            -Destination (Join-Path $base 'outputs/hu-lan-observer-debug.apk')
    }
    if ($IncludeTests) {
        $gradle += @(':app:testDebugUnitTest', ':app:assembleDebug', ':app:assembleDebugAndroidTest')
    } elseif ($IncludeObserver) {
        $gradle += ':app:assembleDebug'
    }
    & ./gradlew.bat @workerArgs @gradle
    Confirm-BuildStep 'Native Android APK'
    $verify = @('-B', 'tools/verify_native.py', $apk, $companion, '--libraries', $libs)
    $signed = @($apk)
    if ($IncludeTests -or $IncludeObserver) {
        $debugApk = Join-Path $base 'outputs/apk/debug/app-debug.apk'
        $verify += @('--also', $debugApk)
        $signed += $debugApk
    }
    if ($IncludeProbe) {
        $probeApk = Join-Path $base 'outputs/hu-offline-probe-debug.apk'
        $verify += @('--also', $probeApk)
        $signed += $probeApk
    }
    if ($IncludeTests) {
        $signed += Join-Path $base 'outputs/apk/androidTest/debug/app-debug-androidTest.apk'
    }
    if ($IncludeObserver) {
        $signed += Join-Path $base 'outputs/hu-lan-observer-debug.apk'
    }
    & python @verify
    Confirm-BuildStep 'Packaged runtime and license verification'
    & python -B tools/apk_signatures.py @signed
    Confirm-BuildStep 'Local preview and QA signatures'
    Get-FileHash -Algorithm SHA256 -LiteralPath $apk, $companion |
        ForEach-Object { Write-Output "$($_.Hash)  $($_.Path)" }
}
finally {
    Pop-Location
    $env:Path = $originalPath
    $env:ANDROID_HOME = $originalSdk
    $env:PYTHONUTF8 = $originalUtf8
    $env:CARGO_BUILD_JOBS = $originalCargoJobs
    $env:RAYON_NUM_THREADS = $originalRayon
    $env:JAVA_TOOL_OPTIONS = $originalJavaOptions
}
