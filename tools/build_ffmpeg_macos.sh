#!/bin/bash
# Build a small static LGPL FFmpeg (ffmpeg + ffprobe) to bundle with the macOS
# app: system frameworks only, nothing from Homebrew, no encoders beyond the
# raw ones the encoder pipes through.  Used by .github/workflows/app.yml.
#   tools/build_ffmpeg_macos.sh VERSION PREFIX
set -euo pipefail
VER=${1:-8.0}
PREFIX=${2:-$PWD/ffmpeg-build}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}
WORK=$(mktemp -d)
cd "$WORK"
curl -fsSL "https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz" -o ffmpeg.tar.xz
tar xf ffmpeg.tar.xz
cd "ffmpeg-$VER"
./configure --prefix="$PREFIX" \
  --enable-static --disable-shared --disable-doc --disable-debug --disable-ffplay \
  --disable-network --disable-autodetect \
  --enable-zlib --enable-bzlib --enable-iconv --enable-audiotoolbox --enable-videotoolbox \
  --disable-encoders --enable-encoder=rawvideo,pcm_s16le \
  --disable-muxers --enable-muxer=rawvideo,pcm_s16le,avi \
  --disable-indevs --enable-indev=lavfi --disable-outdevs \
  --extra-cflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
  --extra-ldflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET"
make -j"$(sysctl -n hw.ncpu)"
make install
cp COPYING.LGPLv2.1 "$PREFIX/FFMPEG-LICENSE.txt"
echo "FFmpeg $VER (LGPL build): https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz" > "$PREFIX/FFMPEG-SOURCE.txt"
# must list only system libraries
otool -L "$PREFIX/bin/ffmpeg"
if otool -L "$PREFIX/bin/ffmpeg" "$PREFIX/bin/ffprobe" | grep -E '/opt/|/usr/local/'; then
  echo "error: links to a non-system library" >&2
  exit 1
fi
