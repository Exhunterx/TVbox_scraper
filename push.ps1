# Rebuild on the TV box and redeploy, from Windows.
#   .\push.ps1            build + install + restart
#   .\push.ps1 -Tests     also run cargo test before installing
param([switch]$Tests)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$tar = Join-Path $root "harvest.tgz"

Push-Location $root
try {
    if (Test-Path $tar) { Remove-Item $tar }

    Write-Host ">> packaging"
    tar -czf $tar --exclude=target --exclude=data --exclude=out `
        src Cargo.toml config.example.json config.json deploy deploy.sh README.md .gitignore
    if ($LASTEXITCODE -ne 0) { throw "tar failed" }

    Write-Host ">> uploading"
    scp -o BatchMode=yes -o RemoteCommand=none -q $tar tvbox:harvest.tgz
    if ($LASTEXITCODE -ne 0) { throw "scp failed" }

    $cmd = @'
set -u
cd "$HOME"
mkdir -p harvest
tar xzf harvest.tgz -C harvest
cd harvest
cargo build --release -j 2 >build.log 2>&1 || { tail -60 build.log; echo "BUILD FAILED"; exit 1; }
tail -5 build.log
if [ "__TESTS__" = "1" ]; then cargo test --release -j 2 >test.log 2>&1 || { tail -60 test.log; echo "TESTS FAILED"; exit 1; }; tail -8 test.log; fi
install -Dm755 target/release/harvest "$PREFIX/bin/harvest"
SVDIR="$PREFIX/var/service" sv restart harvest 2>/dev/null || true
sleep 1
SVDIR="$PREFIX/var/service" sv status harvest || true
ls -lh "$PREFIX/bin/harvest"
'@.Replace("__TESTS__", $(if ($Tests) { "1" } else { "0" }))

    $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($cmd))
    Write-Host ">> building on box (armv7)"
    ssh -T -o BatchMode=yes -o RemoteCommand=none tvbox "echo $b64 | base64 -d | bash"
}
finally {
    Pop-Location
}
