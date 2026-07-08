# Local development server (Windows). Container uses entrypoint.sh instead.
$env:CONFIG_DIR = "dev-config"
$env:DOWNLOADS_DIR = "dev-downloads"
& "$PSScriptRoot\..\.venv\Scripts\python.exe" -m uvicorn app.main:app --port 8123 --reload --timeout-graceful-shutdown 3
