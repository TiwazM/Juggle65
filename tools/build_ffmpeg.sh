#!/bin/bash
# Build a small static LGPL FFmpeg (ffmpeg + ffprobe) to bundle with the app:
# every demuxer, decoder and filter, but only the raw encoders and muxers the
# encoder pipes through (plus AVI and lavfi for the CI smoke test), and no
# libraries beyond the system's.  Used by .github/workflows/app.yml.
#
#   tools/build_ffmpeg.sh TARGET VERSION PREFIX
#
# TARGET: macos (on a Mac), linux (on Linux; needs nasm), windows (cross-built
# on Linux; needs mingw-w64, libz-mingw-w64-dev and nasm).
set -euo pipefail
TARGET=${1:?macos, linux or windows}
VER=${2:-8.0}
PREFIX=${3:-$PWD/ffmpeg-build}
mkdir -p "$PREFIX"
PREFIX=$(cd "$PREFIX" && pwd)
WORK=$(mktemp -d)
cd "$WORK"
curl -fsSL "https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz" -o ffmpeg.tar.xz
tar xf ffmpeg.tar.xz
cd "ffmpeg-$VER"

common=(
  --prefix="$PREFIX" --enable-static --disable-shared --disable-doc --disable-debug --disable-ffplay
  --disable-network --disable-autodetect
  --disable-encoders --enable-encoder=rawvideo,pcm_s16le
  --disable-muxers --enable-muxer=rawvideo,pcm_s16le,avi
  --disable-indevs --enable-indev=lavfi --disable-outdevs
)
case "$TARGET" in
  macos)
    export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}
    ./configure "${common[@]}" --enable-pthreads --enable-zlib --enable-bzlib \
      --enable-audiotoolbox --enable-videotoolbox \
      --extra-cflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
      --extra-ldflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET"
    JOBS=$(sysctl -n hw.ncpu)
    EXE=""
    ;;
  linux)
    ./configure "${common[@]}" --enable-pthreads --enable-zlib
    JOBS=$(nproc)
    EXE=""
    ;;
  windows)
    ./configure "${common[@]}" --target-os=mingw32 --arch=x86_64 --cross-prefix=x86_64-w64-mingw32- \
      --enable-w32threads --enable-zlib --pkg-config-flags=--static --extra-ldflags=-static
    JOBS=$(nproc)
    EXE=".exe"
    ;;
  *)
    echo "unknown target $TARGET" >&2
    exit 2
    ;;
esac
make -j"$JOBS"
make install
cp COPYING.LGPLv2.1 "$PREFIX/FFMPEG-LICENSE.txt"
echo "FFmpeg $VER (LGPL build, see tools/build_ffmpeg.sh): https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz" > "$PREFIX/FFMPEG-SOURCE.txt"
ls -la "$PREFIX/bin"

# the binaries may only use libraries every system has
case "$TARGET" in
  macos)
    otool -L "$PREFIX/bin/ffmpeg"
    if otool -L "$PREFIX/bin/ffmpeg" "$PREFIX/bin/ffprobe" | grep -E '/opt/|/usr/local/'; then
      echo "error: links to a non-system library" >&2
      exit 1
    fi
    ;;
  linux)
    ldd "$PREFIX/bin/ffmpeg"
    if ldd "$PREFIX/bin/ffmpeg" "$PREFIX/bin/ffprobe" | grep -vE 'linux-vdso|ld-linux|lib(c|m|z|pthread|dl|rt)\.so|^/|:$'; then
      echo "error: links to an unexpected library" >&2
      exit 1
    fi
    ;;
  windows)
    x86_64-w64-mingw32-objdump -p "$PREFIX/bin/ffmpeg$EXE" | grep 'DLL Name' || true
    if x86_64-w64-mingw32-objdump -p "$PREFIX/bin/ffmpeg$EXE" "$PREFIX/bin/ffprobe$EXE" | grep 'DLL Name' \
        | grep -viE 'kernel32|user32|advapi32|bcrypt|msvcrt|ucrtbase|api-ms-win|ole32|shell32|shlwapi|ws2_32|psapi|gdi32|secur32|mfplat|crypt32'; then
      echo "error: needs a DLL Windows does not have" >&2
      exit 1
    fi
    ;;
esac
