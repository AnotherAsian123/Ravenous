# Ravenous

Self-hosted Twitter/X media downloader for Unraid. Drop a post link in,
Ravenous grabs every image and video belonging to that post in original
quality, queues them for review, and batch-downloads them into per-account
folders.

> Work in progress — full documentation lands with the first release.

## Run

```yaml
# docker-compose.yml
services:
  ravenous:
    image: ghcr.io/anotherasian123/ravenous:latest
    ports:
      - "8080:8080"
    environment:
      - PUID=99
      - PGID=100
      - TZ=Etc/UTC
    volumes:
      - ./config:/config
      - ./downloads:/downloads
```

## Development

```
python -m venv .venv
.venv/Scripts/pip install -r requirements.txt -r requirements-dev.txt
$env:CONFIG_DIR="dev-config"; $env:DOWNLOADS_DIR="dev-downloads"
.venv/Scripts/uvicorn app.main:app --reload
```
