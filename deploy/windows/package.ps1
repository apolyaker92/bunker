# Builds the Windows downloads into target\package. Needs NSIS 3: -Nsis says where makensis.exe is.
# -Key is the secret key for updates. Without it the server gets no installer to offer.
param([string]$Nsis = "makensis", [string]$Key = "$HOME\.bunker\update.key")
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$platform = "x86_64-pc-windows-msvc"
$build = "$root\target\package-build"
$release = "$build\release"
$out = "$root\target\package"

function Stop-OnFailure($what) { if ($LASTEXITCODE -ne 0) { throw "$what failed" } }

# The licenses of everything that ends up in the program
function Write-Licenses($package, $more, $to) {
    $sources = Get-ChildItem "$(if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$HOME\.cargo" })\registry\src" -Directory
    $crates = cargo tree -p $package -e normal --target $platform --prefix none --format "{p}|{l}" |
        ForEach-Object { $_ -replace ' \(\*\)$' } | Sort-Object -Unique
    Stop-OnFailure "cargo tree"
    $users = [ordered]@{}
    foreach ($crate in $crates) {
        if ($crate -notmatch '^(\S+) v(\S+?)(?: \(proc-macro\))?\|(.*)$') { continue }
        $name = "$($Matches[1]) $($Matches[2])"
        $license = $Matches[3]
        $texts = $sources | ForEach-Object { "$($_.FullName)\$($name -replace ' ', '-')" } | Where-Object { Test-Path $_ } |
            Get-ChildItem -File | Where-Object Name -Match '^(licen[cs]e|copying|notice|unlicense)' |
            ForEach-Object { [IO.File]::ReadAllText($_.FullName).Trim() -replace "`r`n", "`n" }
        if (-not $texts) { $texts = @("License: $license") }
        foreach ($text in $texts) { $users[$text] = @($users[$text] | Where-Object { $_ }) + $name }
    }
    $parts = @("Bunker`n`n" + [IO.File]::ReadAllText("$root\LICENSE").Trim())
    foreach ($extra in $more.GetEnumerator()) { $parts += "$($extra.Key)`n`n" + [IO.File]::ReadAllText($extra.Value).Trim() }
    foreach ($text in $users.Keys) { $parts += ($users[$text] -join ", ") + "`n`n" + $text }
    $line = "`n`n" + "=" * 80 + "`n`n"
    $all = ($parts -join $line) -replace "`r?`n", "`r`n"
    [IO.File]::WriteAllText($to, "$all`r`n")
}

Push-Location $root
try {
    # Keeps this computer's folders out of the programs. These flags replace the ones in .cargo/config.toml.
    $flags = $env:CARGO_ENCODED_RUSTFLAGS
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        "-Ctarget-feature=+crt-static", "-Clink-arg=/PDBALTPATH:%_PDB%",
        "--remap-path-prefix=$HOME=home", "--remap-path-prefix=$root=bunker"
    ) -join [char]0x1f
    try { cargo build --release --locked --target-dir $build } finally { $env:CARGO_ENCODED_RUSTFLAGS = $flags }
    Stop-OnFailure "The build"
    $version = ([regex]'(?m)^version = "(.+)"').Match([IO.File]::ReadAllText("$root\crates\app\Cargo.toml")).Groups[1].Value
    if (Test-Path $out) { Remove-Item $out -Recurse -Force }
    $client = New-Item -ItemType Directory "$out\client"
    $server = New-Item -ItemType Directory "$out\bunker-server"

    $webrtc = Get-ChildItem "$release\build\*\out\livekit_webrtc\livekit\*\*\LICENSE.md" | Select-Object -First 1
    if (-not $webrtc) { throw "WebRTC's license was not found" }
    Write-Licenses "bunker" ([ordered]@{
        "WebRTC" = $webrtc.FullName
        "DPDFNet, the noise filter's model" = "$root\crates\app\dpdfnet\LICENSE.txt"
        "The fonts Archivo and Kode Mono" = "$root\crates\app\fonts\OFL.txt"
    }) "$client\LICENSES.txt"
    Copy-Item "$release\bunker.exe" $client
    & $Nsis /V2 /INPUTCHARSET UTF8 "/DVERSION=$version" "/DFROM=$client" "/DTO=$out\bunker-setup-$version.exe" "$PSScriptRoot\client.nsi"
    Stop-OnFailure "makensis"

    Write-Licenses "bunker-server" @{ "The fonts Archivo and Kode Mono" = "$root\crates\app\fonts\OFL.txt" } "$server\LICENSES.txt"
    Copy-Item "$release\bunker-server.exe" $server
    Copy-Item "$PSScriptRoot\server.txt" "$server\README.txt"
    if (Test-Path $Key) {
        $updates = New-Item -ItemType Directory "$server\updates"
        Copy-Item "$out\bunker-setup-$version.exe" "$updates\bunker-setup.exe"
        & "$release\bunker-update.exe" sign $Key $version "$updates\bunker-setup.exe" "$updates\bunker-setup.json"
        Stop-OnFailure "Signing"
    } else { Write-Warning "$Key is not there, so clients get no update from this server" }
    Compress-Archive $server "$out\bunker-server-$version-windows-x64.zip"

    Remove-Item $client, $server -Recurse -Force
    $sums = Get-ChildItem $out | Get-FileHash | ForEach-Object { "$($_.Hash.ToLower())  $(Split-Path $_.Path -Leaf)`n" }
    # Without \r, or Linux can't check them
    [IO.File]::WriteAllText("$out\SHA256SUMS.txt", -join $sums)
    Get-ChildItem $out | Select-Object Name, Length
} finally { Pop-Location }
