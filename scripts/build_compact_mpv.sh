#!/usr/bin/env bash
set -euo pipefail
# MSYS2 MINGW64 tools: git (or Git for Windows), make, diffutils, GCC, Meson,
# Ninja, NASM and pkgconf. Install the MINGW64 packages for libass, libjxl, dav1d,
# shaderc, glslang, spirv-tools, spirv-cross, libiconv and zlib.
export PATH="/mingw64/bin:/usr/bin:/c/Program Files/Git/cmd:$PATH"
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.autocrlf GIT_CONFIG_VALUE_0=false
base="$(cd "$(dirname "$0")/.." && pwd)"
src="$base/libmpv/src"
# FFmpeg and Meson store absolute paths in generated build files.
# Use fresh build directories after moving the source tree out of target.
build_root="$base/libmpv/build"
profile="${1:-d3d11}"
work="$build_root/$profile"
output="$base/dist"
ff_lto=()
meson_lto=()
d3d11=enabled
opengl=enabled
shader_libs="-lglslang -lSPIRV-Tools-opt -lSPIRV-Tools "
case "$profile" in
  d3d11) ;;
  opengl-lto|d3d11-lto)
    ff_lto=(--ar=gcc-ar --ranlib=gcc-ranlib --nm=gcc-nm --enable-lto --disable-stripping)
    meson_lto=(-Db_lto=true)
    if [[ "$profile" == d3d11-lto ]]; then
      opengl=disabled
      output="$output/$profile"
    else
      d3d11=disabled
      shader_libs=""
    fi
    ;;
  *) printf 'Usage: %s [d3d11|opengl-lto|d3d11-lto]\n' "$0" >&2; exit 2 ;;
esac
prefix="$work/prefix"
mkdir -p "$src" "$work/ffbuild" "$output"
fetch() {
  local dir="$src/$1" url="$2" revision="$3"
  if [[ ! -d "$dir/.git" ]]; then
    git init "$dir"
    git -C "$dir" fetch --depth 1 "$url" "$revision"
    git -C "$dir" checkout --detach FETCH_HEAD
  fi
  test "$(git -C "$dir" rev-parse HEAD)" = "$revision"
}
fetch mpv https://github.com/mpv-player/mpv.git b0841e8c4d156b8403dc1876c4cbd9011eb583f3
fetch ffmpeg https://github.com/FFmpeg/FFmpeg.git 1041abdc962f4cc4f394aa8de9dc5236c0c3b9e7
fetch libplacebo https://github.com/haasn/libplacebo.git 275f7dea27924cdd34ab2e6c20e448b6bc4fab65
git -C "$src/libplacebo" submodule update --init --depth 1 -- 3rdparty/fast_float 3rdparty/glad 3rdparty/jinja 3rdparty/markupsafe
cd "$work/ffbuild"
"$src/ffmpeg/configure" \
  --prefix="$prefix" \
  --cc=gcc "${ff_lto[@]}" \
  --disable-autodetect \
  --disable-programs \
  --disable-doc \
  --disable-debug \
  --disable-network \
  --disable-everything \
  --enable-static \
  --disable-shared \
  --enable-small \
  --disable-avdevice \
  --enable-zlib \
  --enable-libdav1d \
  --enable-libjxl \
  --enable-protocol=file,pipe \
  --enable-demuxer=mov,matroska,avi,asf,mpegps,mpegts,flv,ogg,wav,mp3,flac,aac,ac3,eac3,dts,ape,wv,aiff,image2,image2pipe,image_jpegxl_pipe,jpegxl_anim,h264,hevc,av1,obu,m4v \
  --enable-decoder=h264,hevc,av1,libdav1d,libjxl,vp8,vp9,mpeg1video,mpeg2video,mpeg4,mjpeg,png,webp,rawvideo,prores,vc1,wmv3,theora,aac,mp3,ac3,eac3,dca,flac,alac,opus,vorbis,ape,wavpack,wmav2,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_s16be,pcm_s24be,ass,ssa,subrip,movtext \
  --enable-parser=h264,hevc,av1,vp9,mpegaudio,mpegvideo,mpeg4video,aac,ac3,dca,flac,opus,mjpeg \
  --enable-filter=scale,format,buffer,buffersink,abuffer,abuffersink,aresample,aformat,volume,atempo,transpose,hflip,vflip,crop,pad,yadif,xstack \
  --enable-d3d11va \
  --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,vp9_d3d11va,av1_d3d11va \
  --extra-cflags="-DJXL_STATIC_DEFINE -DJXL_THREADS_STATIC_DEFINE -ffunction-sections -fdata-sections"
make -j"${NUMBER_OF_PROCESSORS:-8}"
make install
# Link the FFmpeg libraries built above and the MSYS2 static codec/rendering libraries.
export PKG_CONFIG_PATH="$(cygpath -m "$prefix/lib/pkgconfig")"
if [[ "$d3d11" == enabled ]]; then
  pc="$prefix/lib/pkgconfig"
  mkdir -p "$pc"
  # MSYS2 names the static shader and SPIRV-Cross implementations differently.
  sed 's/-lshaderc_shared/-lshaderc_combined -lglslang -lMachineIndependent -lGenericCodeGen -lOSDependent -lSPIRV -lSPIRV-Tools-opt -lSPIRV-Tools -lstdc++/' /mingw64/lib/pkgconfig/shaderc.pc > "$pc/shaderc.pc"
  sed 's/-lspirv-cross-c-shared/-lspirv-cross-c -lspirv-cross-glsl -lspirv-cross-hlsl -lspirv-cross-msl -lspirv-cross-cpp -lspirv-cross-reflect -lspirv-cross-core -lstdc++/' /mingw64/lib/pkgconfig/spirv-cross-c-shared.pc > "$pc/spirv-cross-c-shared.pc"
  # pkgconf relocates prefixes relative to the .pc location. These two live outside MSYS2.
  sed -i "s|^prefix=.*|prefix=$(cygpath -m /mingw64)|" "$pc/shaderc.pc" "$pc/spirv-cross-c-shared.pc"
fi
meson setup --reconfigure "$work/plbuild" "$src/libplacebo" --prefix="$(cygpath -m "$prefix")" --libdir=lib \
  --buildtype=minsize "${meson_lto[@]}" --default-library=static --prefer-static -Dauto_features=disabled \
  -Ddemos=false -Dd3d11="$d3d11" -Dopengl="$opengl" -Dshaderc="$d3d11" \
  -Dc_args="-I$(cygpath -m /mingw64/include/spirv_cross)"
meson compile -C "$work/plbuild"
meson install -C "$work/plbuild"
meson setup --reconfigure --clearcache "$work/mpbuild" "$src/mpv" --buildtype=minsize "${meson_lto[@]}" --prefer-static --wrap-mode=nofallback -Dauto_features=disabled -Dcplayer=false -Dlua=disabled -Dwin32-threads=enabled -Dwasapi=enabled -Dd3d11="$d3d11" -Dshaderc="$d3d11" -Dspirv-cross="$d3d11" -Dd3d-hwaccel="$d3d11" -Dgl-win32="$opengl" -Dgl="$opengl" -Diconv=enabled -Dvector=enabled -Dc_args="-ffunction-sections -fdata-sections -I$(cygpath -m /mingw64/include/spirv_cross)" -Dc_link_args="-Wl,--gc-sections -static -static-libgcc ${shader_libs}-lhwy -lbrotlidec -lbrotlicommon -ljxl_cms -lntdll -luserenv -lstdc++"
meson compile -C "$work/mpbuild"
strip -o "$output/libmpv-2.dll" "$work/mpbuild/libmpv-2.dll"
printf '%s\n' "$(cygpath -w "$output/libmpv-2.dll")"
