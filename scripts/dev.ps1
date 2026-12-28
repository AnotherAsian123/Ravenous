# Local development server (Windows). Container uses entrypoint.sh instead.
$env:CONFIG_DIR = "dev-config"
$env:DOWNLOADS_DIR = "dev-downloads"
$env:PORT = "8123"
Set-Location "$PSScriptRoot\.."
cargo run
