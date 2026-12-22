# Builds the release zip: dist/mt5-fleet-v<version>-windows-x64.zip
# Layout matters: mt5-fleet.exe looks for worker/mt5_worker.py next to itself.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value
    if (-not $version) { throw "version not found in Cargo.toml" }

    cargo build --release --locked -p fleet-app
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $name = "mt5-fleet-v$version-windows-x64"
    $stage = Join-Path $root "target/package/$name"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force "$stage/worker", "$stage/docs", "dist" | Out-Null
    Copy-Item "target/release/mt5-fleet.exe", "README.md", "LICENSE" $stage
    Copy-Item "worker/mt5_worker.py" "$stage/worker"
    Copy-Item "docs/MULTI-TERMINAL.md", "docs/ARCHITECTURE.md", "docs/PROTOCOL.md" "$stage/docs"

    $zip = Join-Path $root "dist/$name.zip"
    Compress-Archive -Path $stage -DestinationPath $zip -Force
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
    Write-Output $zip
}
finally { Pop-Location }
