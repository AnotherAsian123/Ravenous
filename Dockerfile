# --- ffmpeg ---------------------------------------------------------------------
# Ravenous and yt-dlp use it to join, tag and caption finished streams, never to
# transcode, so it is built with every container format but only the codecs that
# needs. Debian's package brings 170 MB of encoders and graphics drivers along.
FROM rust:1.100-trixie AS ffmpeg
WORKDIR /ffmpeg
# n8.1.4
RUN git init -q . \
    && git fetch -q --depth 1 https://github.com/FFmpeg/FFmpeg b591b1fc0f69af869a2462963b96ef8aeeb456b6 \
    && git checkout -q FETCH_HEAD && rm -r .git
RUN ./configure --prefix=/out --disable-doc --disable-debug --disable-ffplay \
        --disable-autodetect --enable-openssl --enable-version3 --enable-zlib \
        --disable-avdevice --disable-hwaccels --disable-x86asm \
        --disable-filters --enable-filter=scale \
        --disable-decoders --enable-decoder=h264,hevc,av1,vp8,vp9,aac,mp3,opus,mjpeg,png,webp,webvtt,subrip,movtext \
        --disable-encoders --enable-encoder=mjpeg,png,webvtt,subrip,movtext \
        --fatal-warnings \
    && make -j"$(nproc)" install

# --- ravenous -------------------------------------------------------------------
FROM rust:1.100-trixie AS ravenous
WORKDIR /build
COPY Cargo.toml Cargo.lock askama.toml ./
# The dependencies on their own first: they change rarely, so this step is cached
RUN mkdir src && touch src/lib.rs && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked
COPY app ./app
COPY src ./src
RUN touch src/lib.rs src/main.rs && cargo build --release --locked

# --- the image ------------------------------------------------------------------
# Python is only here for yt-dlp and gallery-dl, the fallbacks for what cannot be
# fetched directly. mutagen lets yt-dlp embed thumbnails.
FROM python:3.12-slim-trixie

ENV CONFIG_DIR=/config \
    DOWNLOADS_DIR=/downloads

RUN pip install --no-cache-dir --root-user-action=ignore yt-dlp gallery-dl mutagen

COPY --from=ffmpeg /out/bin/ffmpeg /out/bin/ffprobe /usr/local/bin/
COPY --from=ravenous /build/target/release/ravenous /usr/local/bin/
COPY --chmod=755 entrypoint.sh /entrypoint.sh

EXPOSE 8080
VOLUME ["/config", "/downloads"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s \
    CMD ["ravenous", "healthcheck"]

ENTRYPOINT ["/entrypoint.sh"]
