# The HTTP server: nothing but one static file, fonts and the certificates of
# public authorities.
#
#   docker build -t mucraft-server .
#   docker run --rm -p 3000:3000 mucraft-server

# There is no C in it, so the compiler of this computer does for the others.
FROM --platform=$BUILDPLATFORM rust:1-alpine AS program
ARG TARGETARCH
# How many programs the compiler runs at once (as many as there are cores when empty).
ARG JOBS=""
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN case "$TARGETARCH" in arm64) cpu=aarch64 ;; *) cpu=x86_64 ;; esac \
    && target=$cpu-unknown-linux-musl && rustup target add $target \
    && RUSTFLAGS="-C linker=rust-lld -C link-self-contained=yes" cargo build --release --locked --target $target ${JOBS:+-j $JOBS} \
    && cp target/$target/release/mucraft-server /mucraft-server

FROM --platform=$BUILDPLATFORM debian:stable-slim AS files
# Liberation for Arial, Times New Roman and Courier New, Carlito for Calibri,
# Caladea for Cambria, DejaVu for signs and further alphabets, Droid for Chinese
# and Japanese, Nanum Gothic for Korean. More packages, such as the larger
# fonts-noto-cjk, are for FONTS.
ARG FONTS=""
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
        fonts-liberation fonts-crosextra-carlito fonts-crosextra-caladea fonts-dejavu-core \
        fonts-droid-fallback fonts-nanum $FONTS \
    && find /usr/share/fonts -name "Nanum*" ! -name "NanumGothic.ttf" -delete
RUN mkdir -p /out/etc/ssl/certs /out/usr/share && install -d -m 1777 /out/tmp \
    && cp /etc/ssl/certs/ca-certificates.crt /out/etc/ssl/certs/ \
    && cp -rL /usr/share/fonts /out/usr/share/ \
    && mkdir /out/licenses && for p in /usr/share/doc/fonts-*; do cp -L "$p/copyright" "/out/licenses/$(basename "$p")"; done

FROM scratch
LABEL org.opencontainers.image.title="MuCraft server" \
      org.opencontainers.image.source="https://github.com/portable-document-format/mucraft-server" \
      org.opencontainers.image.licenses="MIT"
COPY --from=files /out/ /
COPY LICENSE THIRD_PARTY.md /licenses/
COPY --from=program /mucraft-server /mucraft-server
USER 65532:65532
EXPOSE 3000
ENTRYPOINT ["/mucraft-server"]
