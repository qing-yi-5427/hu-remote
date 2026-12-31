#Requires -Version 7.0
<#
.SYNOPSIS
Build Hu for Windows, Android, or both in a single checkout.
.EXAMPLE
./build.ps1 -CheckOnly
.EXAMPLE
./build.ps1 Both -Test -OutputDirectory dist/local-build
.EXAMPLE
./build.ps1 Android -AndroidVariant Debug -TabletMedia
#>
[CmdletBinding()]
param(
    [Parameter(Position=0)]
    [ValidateSet('Both','Windows','Android')][string]$Platform='Both',
    [ValidateSet('Preview','Debug','Release')][string]$AndroidVariant='Preview',
    [switch]$Offline,
    [switch]$Legacy,
    [switch]$ReuseAac,
    [string]$MakePackage,
    [string]$NasmPackage,
    [switch]$Test,
    [switch]$CheckOnly,
    [switch]$Archives,
    [switch]$TabletMedia,
    [string]$OutputDirectory=(Join-Path $PSScriptRoot 'dist/platforms')
)

$ErrorActionPreference='Stop'
$destination=[IO.Path]::GetFullPath($OutputDirectory,$PWD.Path)
$forWindows=$Platform -in 'Both','Windows'
$forAndroid=$Platform -in 'Both','Android'
if ($TabletMedia -and (!$forAndroid -or $AndroidVariant -ne 'Debug')) { throw '-TabletMedia requires Android Debug.' }
if ($Archives -and !$forWindows) { throw '-Archives requires Windows or Both.' }
$oldPath=$env:Path
$oldHome=$env:ANDROID_HOME
$oldOffline=$env:CARGO_NET_OFFLINE
$localSigning=$null
function Invoke-HuTool([string]$Tool,[string[]]$Parameters) {
    & $Tool @Parameters
    if ($LASTEXITCODE -ne 0) { throw "$Tool failed (exit $LASTEXITCODE)" }
}

function Invoke-HuGradle([string[]]$Tasks) {
    if (!$localSigning) {
        Invoke-HuTool ./android/gradlew.bat $Tasks
        return
    }
    # Scope this Windows account's local credentials to one Gradle invocation.
    # Nothing sensitive in the checkout, command arguments or persistent env.
    $blob=[IO.File]::ReadAllBytes((Join-Path $localSigning 'passphrase.dpapi'))
    $bytes=[Security.Cryptography.ProtectedData]::Unprotect($blob,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
    try {
        $env:HU_SIGN_FILE=Join-Path $localSigning 'hu-android.p12'
        $env:HU_SIGN_PASSWORD=[Convert]::ToBase64String($bytes)
        $env:HU_SIGN_ALIAS='hu-android'
        Invoke-HuTool ./android/gradlew.bat $Tasks
    }
    finally {
        $env:HU_SIGN_ALIAS=$null
        $env:HU_SIGN_PASSWORD=$null
        $env:HU_SIGN_FILE=$null
        [Array]::Clear($bytes,0,$bytes.Length)
    }
}

Push-Location $PSScriptRoot
try {
    $env:Path=$env:Path.Replace([string][char]34,'')
    if ($Offline) { $env:CARGO_NET_OFFLINE='true' }
    if ($Test -or $CheckOnly) {
        if ($forWindows -and !(Get-Command node -CommandType Application -ErrorAction SilentlyContinue)) {
            throw 'The Windows reference tests need Node.js on PATH (tested with Node 24).'
        }
        # Each suite has its own imports. Discover separately so an empty
        # top-level discovery cannot silently skip the nested suites.
        $suites = @()
        if ($forWindows) { $suites += 'qa','qa/native','qa/native/audio','qa/native/avc' }
        if ($forAndroid) { $suites += 'android/tests' }
        foreach ($suite in $suites) {
            Write-Host "Checking $suite"
            Invoke-HuTool python @('-B','-X','utf8','-m','unittest','discover','-b','-s',$suite,'-p','test_*.py')
        }
        if ($CheckOnly) { return }
    }
    if ($forAndroid) {
        if (!$env:ANDROID_HOME) { $env:ANDROID_HOME=$env:ANDROID_SDK_ROOT }
        if (!$env:ANDROID_HOME) { $env:ANDROID_HOME=Join-Path $env:LOCALAPPDATA 'Android/Sdk' }
        $tools = Get-ChildItem -Directory -LiteralPath (Join-Path $env:ANDROID_HOME 'build-tools') |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' -and [version]$_.Name -ge [version]'35.0.0' } |
            Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
        if (!$tools) { throw 'Install Android SDK Build Tools 35 or newer to check 16 KiB APK alignment.' }
        if ($AndroidVariant -eq 'Release') {
            if ($env:HU_SIGN_FILE -or $env:HU_SIGN_PASSWORD -or $env:HU_SIGN_ALIAS -or $env:HU_KEY_PASSWORD) {
                if (!($env:HU_SIGN_FILE -and $env:HU_SIGN_PASSWORD -and $env:HU_SIGN_ALIAS)) {
                    throw 'Incomplete Android signing configuration. Check HU_SIGN_FILE, HU_SIGN_PASSWORD and HU_SIGN_ALIAS.'
                }
            } else {
                $localSigning=Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'HuRemoteSigning/top.qyvega.hu'
                foreach ($required in 'hu-android.p12','passphrase.dpapi','certificate.sha256') {
                    if (!$IsWindows -or !(Test-Path -LiteralPath (Join-Path $localSigning $required) -PathType Leaf)) {
                        throw 'No local Android signing key. Supply HU_SIGN_FILE, HU_SIGN_PASSWORD and HU_SIGN_ALIAS or use Preview.'
                    }
                }
            }
        }
    }
    if ($Test -and $Legacy) {
        $shared = Get-ChildItem -Path 'vendor/viewer/ard/tests/test.*.js'
        Invoke-HuTool node (@('--test','--test-concurrency=4')+$shared.FullName)
    }
    if ($forWindows) {
        if ($Legacy) {
            $out=Join-Path $destination 'windows-x64'
            if ($Test) {
                Invoke-HuTool cargo @('test','--workspace','--exclude','ard-desktop','--all-features','--locked','--','--test-threads=1')
                Invoke-HuTool cargo @('test','-p','ard-desktop','--all-features','--locked','--','--test-threads=1')
                Invoke-HuTool python @('-B','tools/generate_license_catalog.py','--check')
            }
            $package=@('-B','tools/package.py','--output-dir',$out)
            if ($Archives) { $package+='--archives' }
            $runtime=$out
        } else {
            if ($Test) {
                Invoke-HuTool cargo @('test','--workspace','--no-default-features','--locked','--','--test-threads=1')
                Invoke-HuTool python @('-B','qa/update_loopback.py')
            }
            # The native delivery always includes the codec, corresponding
            # sources and notices. Keep installed folders out of staging.
            $out=Join-Path $destination 'native-windows'
            $runtime=Join-Path $out 'Windows-x64'
            $package=@('-B','tools/package_native.py','--stable','--output-dir',$out)
            if ($Offline) { $package+='--offline' }
            if ($MakePackage) { $package+=@('--make-package',$MakePackage) }
            if ($NasmPackage) { $package+=@('--nasm-package',$NasmPackage) }
            if ($env:CARGO_BUILD_JOBS -match '^[1-9][0-9]?$') { $package+=@('-j',$env:CARGO_BUILD_JOBS) }
        }
        Invoke-HuTool python $package
        $manifest=Get-Content -LiteralPath (Join-Path $out 'update.json') -Raw | ConvertFrom-Json
        $binary=Get-Item -LiteralPath (Join-Path $runtime 'hu-remote.exe')
        if ($manifest.size -ne $binary.Length -or $manifest.sha256 -ne (Get-FileHash -LiteralPath $binary.FullName -Algorithm SHA256).Hash) {
            throw 'Windows manifest mismatch.'
        }
        if ($binary.VersionInfo.ProductVersion -ne $manifest.version -or $binary.VersionInfo.FileVersion -ne $manifest.version) {
            throw 'Windows binary version differs from the update manifest.'
        }
        Write-Host "Windows $($manifest.version)  $($binary.FullName)"
    }
    if ($forAndroid) {
        $variant=$AndroidVariant.ToLowerInvariant()
        $variantTitle=$variant.Substring(0,1).ToUpperInvariant()+$variant.Substring(1)
        $out=Join-Path $destination 'android'
        $wrapperDigest=(Get-FileHash android/gradle/wrapper/gradle-wrapper.jar -Algorithm SHA256).Hash
        if ($wrapperDigest -ne 'cb0da6751c2b753a16ac168bb354870ebb1e162e9083f116729cec9c781156b8') {
            throw 'Unexpected Gradle 8.7 wrapper checksum.'
        }
        if ($Offline -and !(Get-ChildItem -LiteralPath (Join-Path ($env:GRADLE_USER_HOME ?? (Join-Path $HOME '.gradle')) 'wrapper/dists/gradle-8.7-bin') -Filter 'gradle.bat' -Recurse -ErrorAction SilentlyContinue)) {
            throw 'Gradle 8.7 has not been cached. Build once without -Offline.'
        }
        $apkRoot='android/app/build'
        if ($Legacy) {
            & ./android/build-relay.ps1 -Offline:$Offline
        } else {
            $apkRoot+='/native'
            $codec=@{}
            if (!$ReuseAac) {
                if ($MakePackage) { $codec.MakePackage=$MakePackage }
                if ($NasmPackage) { $codec.NasmPackage=$NasmPackage }
            }
            $testMedia = $Test -or $variant -eq 'debug'
            & ./android/build-native.ps1 -PrepareOnly -IncludeTests:$testMedia -Offline:$Offline -ReuseAac:$ReuseAac @codec
        }
        if ($Legacy -and ($Test -or $variant -eq 'debug')) {
            $fixtures=@('-B','android/tests/media-fixtures.py')
            if ($TabletMedia) { $fixtures+='--tablet' }
            Invoke-HuTool python $fixtures
        }
        if ($Test -and $Legacy) {
            $scripts = Get-ChildItem -Path 'android/tests/*.mjs' | Where-Object Name -ne 'hp-loopback.mjs'
            Invoke-HuTool node (@('--test')+$scripts.FullName)
            Invoke-HuTool cargo @('test','--release','--manifest-path','android/relay/Cargo.toml','--locked','--features','legacy','--','--include-ignored')
        } elseif ($Test) {
            Invoke-HuTool cargo @('test','--manifest-path','android/relay/Cargo.toml','--locked','--no-default-features')
        }
        $tasks=@('-p','android','--no-daemon','--console=plain',':app:noticeInputs',":app:assemble$variantTitle")
        $tasks+="-PhuNative=$((!$Legacy).ToString().ToLowerInvariant())"
        if ($Offline) { $tasks+='--offline' }
        if ($Test) { $tasks+=@(':app:testDebugUnitTest',":app:lint$variantTitle") }
        if ($variant -eq 'debug') { $tasks+=':app:assembleDebugAndroidTest' }
        Invoke-HuGradle $tasks
        $apkDir="$apkRoot/outputs/apk/$variant"
        $metadata=Get-Content -LiteralPath "$apkDir/output-metadata.json" -Raw | ConvertFrom-Json
        $entry=$metadata.elements | Select-Object -First 1
        if ($forWindows -and $manifest.version -ne $entry.versionName) {
            throw 'Android and Windows application versions differ.'
        }
        $v=[version]$entry.versionName
        if ($entry.versionCode -ne ($v.Major * 1000000L + $v.Minor * 1000L + $v.Build)) {
            throw 'Android versionName and versionCode do not match.'
        }
        $source=Join-Path $apkDir $entry.outputFile
        if ($Legacy) {
            Invoke-HuTool python @('-B','android/tools/notices.py','--apk',$source)
        } else {
            $companion="$apkRoot/outputs/hu-android-aac-source.zip"
            Invoke-HuTool python @('-B','android/tools/verify_native.py',$source,$companion,'--libraries',"$apkRoot/generated/nativeJni")
        }
        if ($variant -eq 'release' -and $metadata.applicationId -ne 'top.qyvega.hu') {
            throw 'Unexpected Android release package.'
        }
        Invoke-HuTool (Join-Path $tools.FullName 'apksigner.bat') @('verify','--verbose',$source)
        if ($localSigning) {
            $expectedCert=(Get-Content -LiteralPath (Join-Path $localSigning 'certificate.sha256') -Raw).Trim()
            $certs=& (Join-Path $tools.FullName 'apksigner.bat') verify --print-certs $source
            $certStatus=$LASTEXITCODE
            # Build Tools versions use either "Signer #1" or "V2 Signer:".
            $signingDigests=@($certs | ForEach-Object {
                if ($_ -match '\bcertificate SHA-256 digest:\s*([0-9a-f]{64})\s*$') { $Matches[1] }
            } | Sort-Object -Unique)
            if ($certStatus -ne 0 -or $expectedCert -notmatch '^[0-9a-f]{64}$' -or
                $signingDigests.Count -ne 1 -or $signingDigests[0] -ne $expectedCert) {
                throw 'Android release certificate mismatch.'
            }
        }
        Invoke-HuTool (Join-Path $tools.FullName 'zipalign.exe') @('-c','-P','16','4',$source)
        [IO.Directory]::CreateDirectory($out) | Out-Null
        $name=if ($variant -eq 'release') { "hu-android-$($entry.versionName).apk" } else { "hu-android-$($entry.versionName)-$variant.apk" }
        if (!$Legacy) { Copy-Item -LiteralPath $companion -Destination $out -Force }
        $output=Join-Path $out $name
        Copy-Item -LiteralPath $source -Destination $output -Force
        $digest=(Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::WriteAllText("$output.sha256","$digest  $name"+[char]10,[Text.UTF8Encoding]::new($false))
        Write-Host "Android $variantTitle  $output"
    }
}
finally {
    $env:Path=$oldPath
    $env:ANDROID_HOME=$oldHome
    $env:CARGO_NET_OFFLINE=$oldOffline
    Pop-Location
}
