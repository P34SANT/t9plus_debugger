param(
    [Parameter(Mandatory=$true)][string]$ReleasePath,
    [string]$BoardIP = "192.168.2.99",
    [string]$User = "xilinx",
    [switch]$AllowLiveHardware
)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$release = (Resolve-Path $ReleasePath).Path
python "$root\scripts\release_manifest.py" verify --root "$root" --output "$release"
if ($LASTEXITCODE -ne 0) { throw "Release verification failed; nothing deployed." }
if (-not $AllowLiveHardware) {
    Write-Host "Release verified offline. Deployment requires -AllowLiveHardware."
    exit 0
}
$id = [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash([System.IO.File]::ReadAllBytes("$release\manifest.json"))).Replace("-","").ToLowerInvariant().Substring(0,16)
$stage = "/home/$User/staging/plink-$id"
ssh "${User}@${BoardIP}" "mkdir -p '$stage/release'"
if ($LASTEXITCODE -ne 0) { throw "SSH staging failed" }
scp "$release\manifest.json" "$release\t9_programmer.bit" "$release\t9_programmer.hwh" "$release\t9_programmer_pcap.bin" "${User}@${BoardIP}:$stage/release/"
if ($LASTEXITCODE -ne 0) { throw "Artifact upload failed" }
$payload = @("scripts", "t9_programmer", "vivado", "constraints", "plink-tray", "hardware")
$archive = Join-Path $env:TEMP "plink-stage-$id.tar.gz"
tar.exe -czf "$archive" --exclude="t9_programmer/plink-rs/target" --exclude="t9_programmer/plink-rs/Cargo.lock" --exclude="__pycache__" --exclude="*.pyc" -C "$root" @payload
if ($LASTEXITCODE -ne 0) { throw "Archive creation failed" }
scp "$archive" "${User}@${BoardIP}:$stage/src.tar.gz"
Remove-Item -Force "$archive" -ErrorAction SilentlyContinue
if ($LASTEXITCODE -ne 0) { throw "Source upload failed" }
ssh "${User}@${BoardIP}" "tar -xzmf '$stage/src.tar.gz' -C '$stage' && rm -f '$stage/src.tar.gz'"
if ($LASTEXITCODE -ne 0) { throw "Source unpack failed" }
# Interactive sudo, never a hard-coded password. No USB/IP/hub actions.
ssh -t "${User}@${BoardIP}" "cd '$stage' && sudo bash t9_programmer/deploy.sh --allow-live-hardware"
if ($LASTEXITCODE -ne 0) { throw "Deployment failed; inspect board journal before retrying." }
