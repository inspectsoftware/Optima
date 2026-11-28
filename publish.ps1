# Builds the runnable, self-contained Rust app into .\publish with one command.
#
#   .\publish.ps1            rebuild publish\Optima.exe
#   .\publish.ps1 -Run       rebuild and start it
#
# Stops any Optima processes running from the output folder, cleans stale payload files while
# keeping Installers\ and Optima-Setup-*.exe intact, compiles optima-app and optima-helper with
# Cargo, and lays down Optima.exe, Optima.Watchdog.exe, the bundled driver package, docs, and
# (when present and not excluded with -NoShield) vendor\shield\Optima.Shield.exe.

param(
    [switch]$Run,
    [string]$Output = "publish",
    [string]$Runtime = "win-x64",
    [string]$Configuration = "Release",
    # Leave Optima Shield out of the payload even when vendor\shield has it. The app is then the
    # same kind of build as one made from source: no protected play, and nothing in it says so.
    [switch]$NoShield
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path

# The output may be an absolute path: the local dev pipeline publishes straight to the
# Desktop\Optima Dev folder.
$out = if ([System.IO.Path]::IsPathRooted($Output)) { $Output } else { Join-Path $root $Output }

# A running instance locks its executables; publishing over them fails.
# Only an instance started from the output folder does that. The installed copy runs from its own
# folder, and stopping it here ended whatever session it was in with nothing put back. A process
# whose path cannot be read is the elevated helper of some Optima, seen from an ordinary shell: it
# is left alone as well. Should it be this folder's, the clean below fails on the locked file and
# says so, which is better than ending the installed copy's helper in the middle of a session.
$outPrefix = $out.TrimEnd('\') + '\'
$stopped = @()
foreach ($name in @("Optima", "Optima.Watchdog", "Optima.Shield")) {
    foreach ($process in Get-Process -Name $name -ErrorAction SilentlyContinue) {
        $path = try { $process.Path } catch { $null }
        if (-not $path) {
            Write-Host "leaving running $name (pid $($process.Id)) alone: it is elevated, so not this folder's to stop"
            continue
        }
        if (-not $path.StartsWith($outPrefix, [StringComparison]::OrdinalIgnoreCase)) {
            Write-Host "leaving running $name (pid $($process.Id)) alone: it runs from $(Split-Path $path -Parent)"
            continue
        }
        Write-Host "stopping running $name (pid $($process.Id))"
        try {
            $process | Stop-Process -Force -ErrorAction Stop
            $stopped += $process
        } catch {}
    }
}
foreach ($process in $stopped) {
    try { $process.WaitForExit(5000) | Out-Null } catch {}
}

# Clean output so files from earlier publishes cannot mix with the new build.
# Guarded: only wipe a folder that is recognizably our own publish output.
# Retried: Windows can hold file locks for a moment after the process exits.
if ((Test-Path $out) -and (Test-Path (Join-Path $out "Optima.exe"))) {
    Write-Host "cleaning $out"
    # Setup installers built from this folder (the local dev pipeline keeps them here, in Installers\
    # and from older runs possibly in the root) are the one thing that survives: a rebuild must not
    # erase the installers made from earlier runs.
    $keepFile = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($setup in Get-ChildItem -Path $out -File -Filter "Optima-Setup-*.exe" -ErrorAction SilentlyContinue) {
        [void]$keepFile.Add($setup.Name)
    }
    $keepDir = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($dirName in @("Installers")) { [void]$keepDir.Add($dirName) }
    $attempts = 0
    while ($true) {
        try {
            foreach ($child in Get-ChildItem -Path $out -Force) {
                if (-not $child.PSIsContainer -and $keepFile.Contains($child.Name)) { continue }
                if ($child.PSIsContainer -and $keepDir.Contains($child.Name)) { continue }
                Remove-Item -Recurse -Force $child.FullName -ErrorAction Stop
            }
            break
        } catch {
            $attempts++
            if ($attempts -ge 10) { throw "could not clean $out after $attempts attempts: $_" }
            Start-Sleep -Milliseconds 500
        }
    }
}

$shieldSrc = Join-Path $root "vendor\shield\Optima.Shield.exe"
$includeShield = (-not $NoShield) -and (Test-Path $shieldSrc)
$profile = if ($Configuration -ieq "Debug") { "debug" } else { "release" }

$prevShieldEnv = $env:OPTIMA_SHIELD_BUNDLED
$env:OPTIMA_SHIELD_BUNDLED = if ($includeShield) { "true" } else { "false" }

Push-Location $root
try {
    $cargoArgs = @("build", "-p", "optima-app", "-p", "optima-helper")
    if ($profile -eq "release") { $cargoArgs += "--release" }
    Write-Host "building optima-app and optima-helper ($Configuration $Runtime)"
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
    if ($null -eq $prevShieldEnv) {
        Remove-Item Env:OPTIMA_SHIELD_BUNDLED -ErrorAction SilentlyContinue
    } else {
        $env:OPTIMA_SHIELD_BUNDLED = $prevShieldEnv
    }
}

$targetDir = Join-Path $root "target\$profile"
$appBin = Join-Path $targetDir "optima.exe"
$helperBin = Join-Path $targetDir "optima-helper.exe"
if (-not (Test-Path $appBin)) { throw "expected binary not found: $appBin" }
if (-not (Test-Path $helperBin)) { throw "expected binary not found: $helperBin" }

New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item $appBin (Join-Path $out "Optima.exe") -Force
Copy-Item $helperBin (Join-Path $out "Optima.Watchdog.exe") -Force

foreach ($doc in @("CHANGELOG.md", "LICENSE", "THIRD-PARTY-NOTICES.md")) {
    $src = Join-Path $root $doc
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $out $doc) -Force
    }
}

$driversSrc = Join-Path $root "drivers"
if (Test-Path $driversSrc) {
    $driversDst = Join-Path $out "drivers"
    foreach ($file in Get-ChildItem $driversSrc -File -Recurse) {
        $relative = $file.FullName.Substring($driversSrc.Length + 1)
        if ($relative -ieq "README.md") { continue }
        $dest = Join-Path $driversDst $relative
        $parent = Split-Path $dest -Parent
        if (-not (Test-Path $parent)) { New-Item -ItemType Directory -Force $parent | Out-Null }
        Copy-Item $file.FullName $dest -Force
    }
}

if ($includeShield) {
    Copy-Item $shieldSrc (Join-Path $out "Optima.Shield.exe") -Force
}

$exe = Join-Path $out "Optima.exe"
$helper = Join-Path $out "Optima.Watchdog.exe"
$exeInfo = Get-Item $exe
$helperInfo = Get-Item $helper
Write-Host ("done: {0} ({1:N1} MB, built {2})" -f $exe, ($exeInfo.Length / 1MB), $exeInfo.LastWriteTime)
Write-Host ("helper: {0} ({1:N1} MB)" -f $helper, ($helperInfo.Length / 1MB))

# Optima Shield is not built here: it arrives as vendor\shield\Optima.Shield.exe. Say which kind of
# payload this is, so a build without it is never published by accident.
if (Test-Path (Join-Path $out "Optima.Shield.exe")) {
    Write-Host "protected play: Optima.Shield.exe is in the payload"
} else {
    Write-Host "protected play: NOT in this payload (no vendor\shield\Optima.Shield.exe). This build runs without it."
}

if ($Run) {
    Start-Process -FilePath $exe -WorkingDirectory $out
    Write-Host "started $exe"
}
