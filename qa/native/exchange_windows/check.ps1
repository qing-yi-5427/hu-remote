# By default each suite uses memory, a local encrypted peer or a tempfile.
# -IsolatedWin32 additionally requires a NEW non-interactive window station.
param([switch]$IsolatedWin32)
$ErrorActionPreference = 'Stop'
$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
Push-Location -LiteralPath $root
try {
    function Invoke-HuExchangeCheck([string]$Executable, [string[]]$Arguments) {
        & $Executable @Arguments
        if ($LASTEXITCODE -ne 0) { throw "$Executable failed with $LASTEXITCODE" }
    }
    Invoke-HuExchangeCheck node @('--test','vendor/viewer/ard/tests/test.mirra-transfer.js','vendor/viewer/ard/tests/test.studio-images.js','vendor/viewer/ard/tests/test.studio-text.js','vendor/viewer/ard/tests/test.windows-save.js')
    Invoke-HuExchangeCheck node @('qa/native/exchange-reference.mjs')
    Invoke-HuExchangeCheck cargo @('test','--locked','-p','ard-core','--','exchange::','session::tests::image_preparation','session::tests::upload_','session::tests::download_','session::tests::cancelled_staging','session::tests::clipboard_')
    Invoke-HuExchangeCheck cargo @('test','--locked','-p','macdesk-studio','--no-default-features','image_clipboard::')
    Invoke-HuExchangeCheck cargo @('test','--locked','-p','ard-desktop','--no-default-features','--','input::','clipboard::','studio::exchange::')
    Invoke-HuExchangeCheck node @('qa/native/input/compare.mjs')
    Invoke-HuExchangeCheck node @('qa/native/exchange_windows/compare.mjs')
    Invoke-HuExchangeCheck python @('-B','qa/native/exchange_windows/loopback.py')
    Invoke-HuExchangeCheck python @('-B','qa/native/exchange_windows/limits.py','--compare-buffered','paths','short-up','multi','reject')
    # A small correctness-only run. See docs/native/input.md for measurements.
    Invoke-HuExchangeCheck python @('-B','qa/native/input/echo.py','--check-markers','--rounds','1','--events','8','--clipboard','2','key','click','phase60','phase120','text4k','png128')
    if ($IsolatedWin32) {
        Invoke-HuExchangeCheck cargo @('test','--locked','-p','ard-desktop','--no-default-features','studio::exchange::isolated::windows_clipboard','--','--ignored','--exact','--nocapture')
    }
} finally {
    Pop-Location
}
