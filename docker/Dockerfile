# Build-Umgebung für Lenny: Linux-Container, cross-compiliert nach Windows (x86_64-pc-windows-gnu).
FROM rust:1-bookworm

RUN apt-get update \
 && apt-get install -y --no-install-recommends mingw-w64 pkg-config \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add x86_64-pc-windows-gnu \
 && rustup component add clippy rustfmt

ENV CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc \
    AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
    CARGO_TARGET_DIR=/target

WORKDIR /src
