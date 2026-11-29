#!/bin/bash
# Build a small static LGPL FFmpeg (ffmpeg + ffprobe) to bundle with the app:
# every demuxer, decoder and filter, but only the raw encoders and muxers the
# encoder pipes through (plus AVI and lavfi for the CI smoke test), and no
# libraries beyond the system's, except dav1d (BSD), built in statically
# because FFmpeg's own AV1 decoder works only with a hardware decoder.
# Used by .github/workflows/app.yml.
#
#   tools/build_ffmpeg.sh TARGET VERSION PREFIX
#
# TARGET: macos (on a Mac), linux (on Linux; needs nasm), windows (cross-built
# on Linux; needs mingw-w64, libz-mingw-w64-dev and nasm). All need meson and
# ninja for dav1d. SRC_DIR may point to a folder that already holds
# ffmpeg-VERSION.tar.xz and dav1d-DAV1D_VERSION.tar.bz2 (skips the downloads).
set -euo pipefail
TARGET=${1:?macos, linux or windows}
VER=${2:-8.0}
PREFIX=${3:-$PWD/ffmpeg-build}
DAV1D_VER=${DAV1D_VERSION:-1.5.5}
mkdir -p "$PREFIX"
PREFIX=$(cd "$PREFIX" && pwd)
WORK=$(mktemp -d)
cd "$WORK"
fetch() {   # fetch NAME URL: the tarball from SRC_DIR if it is there, else download it
  if [ -n "${SRC_DIR:-}" ] && [ -f "$SRC_DIR/$1" ]; then cp "$SRC_DIR/$1" .; else curl -fsSL "$2" -o "$1"; fi
}
fetch "ffmpeg-$VER.tar.xz" "https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz"
fetch "dav1d-$DAV1D_VER.tar.bz2" "https://code.videolan.org/videolan/dav1d/-/archive/$DAV1D_VER/dav1d-$DAV1D_VER.tar.bz2"
tar xf "ffmpeg-$VER.tar.xz"
tar xf "dav1d-$DAV1D_VER.tar.bz2"
[ "$TARGET" = macos ] && export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}

# dav1d, the AV1 decoder: a static library FFmpeg finds through pkg-config
DEPS="$WORK/deps"
dav1d_opts=(--prefix="$DEPS" --libdir=lib --default-library=static --buildtype=release
  -Denable_tools=false -Denable_examples=false -Denable_tests=false -Denable_docs=false)
[ "$TARGET" = windows ] && dav1d_opts+=(--cross-file="$WORK/dav1d-$DAV1D_VER/package/crossfiles/x86_64-w64-mingw32.meson")
(cd "dav1d-$DAV1D_VER" && meson setup build "${dav1d_opts[@]}" && ninja -C build install)
export PKG_CONFIG_LIBDIR="$DEPS/lib/pkgconfig"     # only our dav1d, never the build machine's libraries

cd "ffmpeg-$VER"

common=(
  --prefix="$PREFIX" --enable-static --disable-shared --disable-doc --disable-debug --disable-ffplay
  --disable-network --disable-autodetect
  --disable-encoders --enable-encoder=rawvideo,pcm_s16le
  --disable-muxers --enable-muxer=rawvideo,pcm_s16le,avi
  --disable-indevs --enable-indev=lavfi --disable-outdevs
  --enable-libdav1d --pkg-config=pkg-config --pkg-config-flags=--static
)
case "$TARGET" in
  macos)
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
      --enable-w32threads --enable-zlib --extra-ldflags=-static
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
{
  cat COPYING.LGPLv2.1
  printf '\n\n---------------------------------------------------------------------------\n'
  printf 'dav1d %s, the AV1 decoder built into this FFmpeg:\n\n' "$DAV1D_VER"
  cat "$WORK/dav1d-$DAV1D_VER/COPYING"
} > "$PREFIX/FFMPEG-LICENSE.txt"
{
  echo "FFmpeg $VER (LGPL build, see tools/build_ffmpeg.sh): https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz"
  echo "with dav1d $DAV1D_VER (BSD-2-Clause): https://code.videolan.org/videolan/dav1d/-/archive/$DAV1D_VER/dav1d-$DAV1D_VER.tar.bz2"
} > "$PREFIX/FFMPEG-SOURCE.txt"
ls -la "$PREFIX/bin"
if [ "$TARGET" != windows ]; then          # (a cross-built .exe can't run here)
  decoders=$("$PREFIX/bin/ffmpeg" -hide_banner -decoders 2>/dev/null || true)
  case "$decoders" in
    *libdav1d*) echo "AV1 decoder: libdav1d" ;;
    *) echo "error: libdav1d missing from the build" >&2; exit 1 ;;
  esac
fi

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
