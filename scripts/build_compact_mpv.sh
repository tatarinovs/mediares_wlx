#!/usr/bin/env bash
set -euo pipefail
# MSYS2 MINGW64 tools: git (or Git for Windows), make, diffutils, GCC, CMake, Meson,
# Ninja, NASM and pkgconf. Install the MINGW64 packages for libass (or fribidi/libunibreak),
# libjxl (or highway/brotli), dav1d, shaderc, glslang, spirv-tools, spirv-cross,
# libiconv and zlib.
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.autocrlf GIT_CONFIG_VALUE_0=false
base="$(cd "$(dirname "$0")/.." && pwd)"
src="$base/libmpv/src"
# FFmpeg and Meson store absolute paths in generated build files.
# Use fresh build directories after moving the source tree out of target.
build_root="$base/libmpv/build"
profile="${1:-d3d11}"
work="$build_root/$profile"
output="$base/dist"
compact=false
d3d11=enabled
opengl=enabled
msystem=MINGW64
toolchain=/mingw64
compiler=gcc
archiver=gcc-ar
ranlib=gcc-ranlib
lto_nm=gcc-nm
strip_tool=strip
iconv_lto=-flto=auto
cpp_runtime=-lstdc++
cold_opt=-Os
cxx_lto=""
hb_lto=-Db_lto=false
icf_flag=""
cmake_lto_args=()
ff_tools=()
ff_lto=()
ff_makefiles=()
meson_lto=()
shader_libs="-lglslang -lSPIRV-Tools-opt -lSPIRV-Tools "
case "$profile" in
  d3d11) ;;
  d3d11-lto|d3d11-lto-gcc)
    compact=true
    opengl=disabled
    if [[ "$profile" == d3d11-lto ]]; then
      msystem=CLANG64
      toolchain=/clang64
      work="$build_root/d3d11-lto-clang64"
      compiler=clang
      archiver=llvm-ar
      ranlib=llvm-ranlib
      lto_nm=llvm-nm
      strip_tool=llvm-strip
      iconv_lto=-flto
      cpp_runtime=-lc++
      cold_opt=-Oz
      cxx_lto=-flto
      hb_lto=-Db_lto=true
      icf_flag="-Wl,--icf=all"
      ff_tools=(--cxx=clang++ --windres=llvm-windres)
      ff_makefiles=(-f Makefile -f "$base/scripts/ffmpeg-hevc-optimize.mk")
    else
      output="$output/$profile"
      work="$build_root/d3d11-lto"
    fi
    ;;
  opengl-lto)
    d3d11=disabled
    shader_libs=""
    ;;
  *) printf 'Usage: %s [d3d11|opengl-lto|d3d11-lto|d3d11-lto-gcc]\n' "$0" >&2; exit 2 ;;
esac
vvc_options=()
if [[ "${MPV_ENABLE_VVC:-0}" == 1 ]]; then
  output="$output/vvc"
  vvc_options=(--enable-decoder=vvc --enable-demuxer=vvc --enable-parser=vvc)
fi
if [[ "${MSYSTEM:-}" != "$msystem" ]]; then
  printf 'Run build_compact_mpv.bat %s or use an MSYS2 %s shell.\n' "$profile" "$msystem" >&2
  exit 2
fi
export PATH="$toolchain/bin:/usr/bin:/c/Program Files/Git/cmd:$PATH"
if [[ "$msystem" == CLANG64 ]]; then
  export CC=clang CXX=clang++ AR=llvm-ar RANLIB=llvm-ranlib NM=llvm-nm RC=llvm-windres
  cmake_lto_args=(-DCMAKE_AR="$(cygpath -m "$toolchain/bin/llvm-ar.exe")" -DCMAKE_RANLIB="$(cygpath -m "$toolchain/bin/llvm-ranlib.exe")")
fi
if [[ "$profile" != d3d11 ]]; then
  ff_lto=(--ar="$archiver" --ranlib="$ranlib" --nm="$lto_nm" --enable-lto --disable-stripping)
  meson_lto=(-Db_lto=true)
fi
prefix="$work/prefix"
prefix_win="$(cygpath -m "$prefix")"
pc="$prefix/lib/pkgconfig"
mkdir -p "$src" "$work/ffbuild" "$output" "$prefix/include" "$pc"

fetch() {
  local dir="$src/$1" url="$2" revision="$3"
  if [[ ! -d "$dir/.git" ]]; then
    git init "$dir"
  fi
  if [[ "$(git -C "$dir" rev-parse HEAD 2>/dev/null || true)" != "$revision" ]]; then
    git -C "$dir" fetch --depth 1 "$url" "$revision"
    git -C "$dir" checkout --force --detach FETCH_HEAD
  fi
  test "$(git -C "$dir" rev-parse HEAD)" = "$revision"
}
meson_setup() {
  local dir="$1"; shift
  if [[ -f "$dir/build.ninja" ]]; then
    meson setup --reconfigure --clearcache "$dir" "$@"
  else
    meson setup "$dir" "$@"
  fi
}

prepare_worktree() {
  local repo="$1" tree="$2" target
  target="$(git -C "$repo" rev-parse HEAD)"
  if [[ ! -f "$tree/.git" ]]; then
    git -C "$repo" worktree add --detach "$tree" "$target"
  elif [[ "$(git -C "$tree" rev-parse HEAD)" != "$target" ]]; then
    git -C "$tree" checkout --force --detach "$target"
  fi
  test "$(git -C "$tree" rev-parse HEAD)" = "$target"
  git -C "$tree" restore --source=HEAD --worktree -- .
}

fetch mpv https://github.com/mpv-player/mpv.git b0841e8c4d156b8403dc1876c4cbd9011eb583f3
fetch ffmpeg https://github.com/FFmpeg/FFmpeg.git 74e4393595cf2b5857f0da925c4e0dd74ea306e5
fetch libplacebo https://github.com/haasn/libplacebo.git 275f7dea27924cdd34ab2e6c20e448b6bc4fab65
git -C "$src/libplacebo" submodule update --init --depth 1 -- 3rdparty/fast_float 3rdparty/glad 3rdparty/jinja 3rdparty/markupsafe

mpv_src="$work/mpv-src"
mpv_build="$work/mpv-build"
prepare_worktree "$src/mpv" "$mpv_src"
git -C "$mpv_src" apply "$base/scripts/mpv-embedded-theme.patch"
if $compact; then
  fetch spirv-cross https://github.com/KhronosGroup/SPIRV-Cross.git 1a6169566c73d3da552748fc372fe2bbb856e46e
  fetch glslang https://github.com/KhronosGroup/glslang.git d1af4663be4afac702c852479b233a93272165b9
  fetch win-iconv https://github.com/win-iconv/win-iconv.git 70a279dcfe6318bbe63e019e33b3230b55c19762
  fetch freetype https://github.com/freetype/freetype.git 0a0221a1347e2f1e07c395263540026e9a0aa7c7
  fetch harfbuzz https://github.com/harfbuzz/harfbuzz.git ed51d202cfd0c29372d3ee056eb0dc715688a410
  fetch libass https://github.com/libass/libass.git 4a05d8127f525943ebf45fdc6497c9e665947f0d
  fetch libjxl https://github.com/libjxl/libjxl.git 5a7da83447212fe4900fc29ce97430b881caa67e
  fetch dav1d https://github.com/videolan/dav1d.git 6c7bee685677fd997a431302be4fea8ea4017606
  git -C "$src/libjxl" submodule update --init --depth 1 -- third_party/skcms
  # gpu-next uses libplacebo for shaders. Keep SPIRV-Cross available to mpv,
  # but omit its legacy shaderc render passes and the unused output drivers.
  git -C "$mpv_src" apply "$base/scripts/mpv-d3d11-gpu-next.patch"
  if [[ "$profile" == d3d11-lto ]]; then
    git -C "$mpv_src" apply "$base/scripts/mpv-heic-parallel.patch"
  fi

  # Static libhwy.pc without -DHWY_SHARED_DEFINE (MSYS2 libhwy.pc forces dllimport on static libjxl)
  sed -e "s|^prefix=.*|prefix=$(cygpath -m $toolchain)|" \
      -e 's|-L\${libdir} -lhwy|@libhwy@|g' \
      -e "s|@libhwy@|$(cygpath -m $toolchain/lib/libhwy.a)|g" \
      -e 's| -DHWY_SHARED_DEFINE||g' \
      $toolchain/lib/pkgconfig/libhwy.pc > "$pc/libhwy.pc"

  # 0. Lean libjxl (MinSizeRel, SSE4+AVX2, no AVX-512 / tools / jpeg transcode)
  rm -rf "$work/jxlbuild"
  cmake -S "$src/libjxl" -B "$work/jxlbuild" -G Ninja \
    -DCMAKE_INSTALL_PREFIX="$prefix_win" \
    -DCMAKE_BUILD_TYPE=MinSizeRel \
    -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF \
    -DJPEGXL_FORCE_SYSTEM_HWY=ON -DJPEGXL_FORCE_SYSTEM_BROTLI=ON \
    -DJPEGXL_ENABLE_TOOLS=OFF -DJPEGXL_ENABLE_MANPAGES=OFF \
    -DJPEGXL_ENABLE_BENCHMARK=OFF -DJPEGXL_ENABLE_EXAMPLES=OFF \
    -DJPEGXL_ENABLE_JNI=OFF -DJPEGXL_ENABLE_SJPEG=OFF \
    -DJPEGXL_ENABLE_OPENEXR=OFF \
    -DJPEGXL_ENABLE_TRANSCODE_JPEG=OFF -DJPEGXL_ENABLE_DOXYGEN=OFF \
    -DJPEGXL_ENABLE_VIEWERS=OFF \
    -DJPEGXL_ENABLE_HWY_AVX3=OFF -DJPEGXL_ENABLE_HWY_AVX3_DL=OFF \
    -DJPEGXL_ENABLE_HWY_AVX3_SPR=OFF -DJPEGXL_ENABLE_HWY_AVX3_ZEN4=OFF \
    "${cmake_lto_args[@]}" \
    -DCMAKE_C_FLAGS="-ffunction-sections -fdata-sections $cxx_lto -UHWY_SHARED_DEFINE" \
    -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections -fno-rtti -fno-exceptions $cxx_lto -UHWY_SHARED_DEFINE" \
    -DHWY_LIBRARY="$(cygpath -m $toolchain/lib/libhwy.a)"
  cmake --build "$work/jxlbuild"
  cmake --install "$work/jxlbuild"
  sed -i 's|-L\${libdir} -ljxl\b|\${libdir}/libjxl.a|g' "$pc/libjxl.pc"
  sed -i 's|-L\${libdir} -ljxl_threads\b|\${libdir}/libjxl_threads.a|g' "$pc/libjxl_threads.pc"
  if [[ -f "$pc/libjxl_cms.pc" ]]; then
    sed -i 's|-L\${libdir} -ljxl_cms\b|\${libdir}/libjxl_cms.a|g' "$pc/libjxl_cms.pc"
  fi

  # 0b. Lean libdav1d (minsize + LTO + trim_dsp, SSE/AVX2 only, no AVX-512 / tools / tests / logging)
  dav1d_src="$work/dav1d-src"
  prepare_worktree "$src/dav1d" "$dav1d_src"
  python3 - "$dav1d_src" <<'PYEOF'
import os, re, sys
root = sys.argv[1]

meson_path = os.path.join(root, 'src', 'meson.build')
lines = open(meson_path, 'r', encoding='utf-8').read().splitlines(True)
kept = [l for l in lines if '_avx512.asm' not in l]
assert len(lines) - len(kept) == 14, f'Expected 14 _avx512.asm lines, got {len(lines) - len(kept)}'
open(meson_path, 'w', encoding='utf-8', newline='\n').write(''.join(kept))

x86_headers = (
    'cdef.h', 'filmgrain.h', 'ipred.h', 'itx.h',
    'loopfilter.h', 'looprestoration.h', 'mc.h', 'pal.h', 'refmvs.h',
)
for fn in x86_headers:
    p = os.path.join(root, 'src', 'x86', fn)
    txt = open(p, 'r', encoding='utf-8').read()
    m = re.search(
        r'^([ \t]*if \(!\(flags & DAV1D_X86_CPU_FLAG_AVX512ICL\)\)[^\n]*\n.*?)(?=\n#endif\s*\n\}\s*$)',
        txt, flags=re.M | re.S,
    )
    assert m, f'AVX512ICL dispatch block not found in {fn}'
    block = m.group(1)
    assert block.count('DAV1D_X86_CPU_FLAG_AVX512ICL') == 1, f'Unexpected AVX512ICL match count in {fn}'
    new_txt = txt[:m.start(1)] + '#if 0\n' + block + '\n#endif' + txt[m.end(1):]
    open(p, 'w', encoding='utf-8', newline='\n').write(new_txt)

cpu_c = os.path.join(root, 'src', 'x86', 'cpu.c')
txt = open(cpu_c, 'r', encoding='utf-8').read()
new_txt, n = re.subn(
    r'([ \t]*if \(X\(xcr0, 0x000000e0\)\)[^\n]*\n[ \t]*if \(X\(r\.ebx, 0xd0230000\) && X\(r\.ecx, 0x00005f42\)\)\n[ \t]*flags \|= DAV1D_X86_CPU_FLAG_AVX512ICL;\n[ \t]*\})',
    r'#if 0\n\1\n#endif',
    txt,
)
assert n == 1, f'Expected 1 AVX512ICL block in cpu.c, got {n}'
open(cpu_c, 'w', encoding='utf-8', newline='\n').write(new_txt)
PYEOF
  meson_setup "$work/dav1d-build" "$dav1d_src" \
    --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize -Ddebug=false "${meson_lto[@]}" --default-library=static --prefer-static \
    -Dbitdepths=8,16 -Denable_asm=true -Dtrim_dsp=true \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Dlogging=false \
    -Dc_args="$cold_opt -ffunction-sections -fdata-sections"
  meson compile -C "$work/dav1d-build"
  meson install -C "$work/dav1d-build"
  sed -i 's|-L\${libdir} -ldav1d\b|\${libdir}/libdav1d.a|g' "$pc/dav1d.pc"

  # FFmpeg's configure puts absolute archive paths before its probe object.
  # Probe with the MSYS2 pkg-config files, then link the compact archives into mpv.
  export PKG_CONFIG_PATH="$(cygpath -m $toolchain/lib/pkgconfig)"
fi

cd "$work/ffbuild"
# The mpegps demuxer uses mpegvideo probing to identify video streams in VOB/MPG.
"$src/ffmpeg/configure" \
  --prefix="$prefix" \
  --cc="$compiler" "${ff_tools[@]}" "${ff_lto[@]}" \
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
  --enable-decoder=h264,hevc,av1,libdav1d,libjxl,vp8,vp9,mpeg1video,mpeg2video,mpeg4,mjpeg,png,webp,rawvideo,prores,vc1,wmv2,wmv3,theora,aac,mp3,ac3,eac3,dca,flac,alac,opus,vorbis,ape,wavpack,wmav2,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_s16be,pcm_s24be,ass,ssa,subrip,movtext \
  --enable-demuxer=rm,dv \
  --enable-demuxer=mpegvideo \
  --enable-decoder=rv10,rv20,rv30,rv40,ra_144,ra_288,cook,atrac3,sipr \
  --enable-decoder=wmv1,wmav1,wmapro,wmalossless,wmavoice,msmpeg4v1,msmpeg4v2,msmpeg4v3,cinepak,indeo3,indeo4,indeo5,h263i,h263p,flv,vp6,vp6a,vp6f,svq1,svq3,dvvideo,ffv1,huffyuv,utvideo \
  --enable-decoder=smc,msvideo1,flashsv,nellymoser \
  --enable-decoder=mp1,mp2,truehd,mlp,amrnb,amrwb,speex,pcm_alaw,pcm_mulaw,pcm_u8,adpcm_ima_wav,adpcm_ms \
  --enable-demuxer=sup,vobsub,mxf,dnxhd,caf,w64,au,tta,tak,mpc,mpc8,dsf,iff,amr,truehd,mlp \
  --enable-decoder=pcm_dvd,pcm_bluray,pgssub,dvdsub,dvbsub \
  --enable-decoder=dnxhd,cfhd,jpeg2000,s302m,qtrle,mjpegb,fraps,cscd,tscc,tscc2 \
  --enable-decoder=tta,tak,mpc7,mpc8,dsd_lsbf,dsd_msbf,dsd_lsbf_planar,dsd_msbf_planar,dst,pcm_s32be,pcm_f64le,pcm_f64be \
  --enable-parser=dnxhd,jpeg2000,dvbsub,dvdsub,tak,amr \
  --enable-demuxer=h263,oma,swf,webvtt \
  --enable-decoder=h263,lagarith,magicyuv,atrac3p,adpcm_ima_qt,adpcm_swf,adpcm_g726,adpcm_g722,webvtt \
  --enable-parser=h263 \
  --enable-parser=h264,hevc,av1,vp9,mpegaudio,mpegvideo,mpeg4video,aac,ac3,dca,flac,opus,mjpeg \
  "${vvc_options[@]}" \
  --enable-filter=scale,format,buffer,buffersink,abuffer,abuffersink,aresample,aformat,volume,atempo,transpose,hflip,vflip,crop,pad,yadif,xstack \
  --enable-d3d11va \
  --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,vp9_d3d11va,vp9_d3d11va2,av1_d3d11va,av1_d3d11va2 \
  --extra-cflags="-DJXL_STATIC_DEFINE -DJXL_THREADS_STATIC_DEFINE -UHWY_SHARED_DEFINE -ffunction-sections -fdata-sections"
make "${ff_makefiles[@]}" -j"${NUMBER_OF_PROCESSORS:-8}"
make "${ff_makefiles[@]}" install

export PKG_CONFIG_PATH="$prefix_win/lib/pkgconfig"
if $compact; then
  # Force FFmpeg pkg-config files to resolve FFmpeg, libjxl & libdav1d from our prefix, never $toolchain/lib.
  python3 - "$pc" "$prefix_win/lib" <<'PYEOF'
import glob, os, re, sys
pc_dir, libdir = sys.argv[1], sys.argv[2]
for p in glob.glob(os.path.join(pc_dir, 'lib*.pc')):
    base = os.path.basename(p)
    if not base.startswith(('libav', 'libsw')):
        continue
    text = open(p, 'r', encoding='utf-8').read()
    text = re.sub(r'-L\$\{libdir\}\s+-l(av\w+|sw\w+)', r'${libdir}/lib\1.a', text)
    text = re.sub(r'(?:-L\S+\s+)?-ljxl\b', f'{libdir}/libjxl.a', text)
    text = re.sub(r'(?:-L\S+\s+)?-ljxl_threads\b', f'{libdir}/libjxl_threads.a', text)
    text = re.sub(r'(?:-L\S+\s+)?-ldav1d\b', f'{libdir}/libdav1d.a', text)
    open(p, 'w', encoding='utf-8').write(text)
PYEOF
  # 1. win-iconv (~15 KB instead of ~1 MB GNU libiconv tables)
  mkdir -p "$work/winiconv"
  "$compiler" "$cold_opt" -DNDEBUG -ffunction-sections -fdata-sections "$iconv_lto" \
    -c "$src/win-iconv/win_iconv.c" -o "$work/winiconv/win_iconv.o"
  rm -f "$prefix/lib/libiconv.a"
  "$archiver" rcs "$prefix/lib/libiconv.a" "$work/winiconv/win_iconv.o"
  cp "$src/win-iconv/iconv.h" "$prefix/include/iconv.h"
  cat > "$pc/iconv.pc" <<EOF
prefix=$prefix_win
exec_prefix=\${prefix}
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: iconv
Description: win-iconv character set conversion
Version: 0.0.10
Libs: \${libdir}/libiconv.a
Cflags: -I\${includedir} -DWINICONV_CONST=
EOF

  # 2. Lean FreeType (TrueType/CFF/SFNT only; no PNG/bzip2/brotli/bitmap/legacy formats)
  freetype_src="$work/freetype-src"
  prepare_worktree "$src/freetype" "$freetype_src"
  python3 - "$freetype_src/modules.cfg" <<'PYEOF'
import re, sys
path = sys.argv[1]
disable = {
    'type1', 'cid', 'pfr', 'type42', 'winfonts', 'pcf', 'bdf',
    'svg', 'sdf', 'lzw', 'bzip2',
    'ftbdf.c', 'ftcid.c', 'ftfstype.c', 'ftgxval.c', 'ftotval.c',
    'ftpfr.c', 'ftpatent.c', 'ftwinfnt.c',
}
lines = open(path, 'r', encoding='utf-8').read().splitlines(True)
out = []
for line in lines:
    m = re.match(r'^(\s*(?:FONT_MODULES|RASTER_MODULES|AUX_MODULES|BASE_EXTENSIONS)\s*\+=\s*(\S+))', line)
    if m and m.group(2) in disable:
        out.append('# ' + line)
    else:
        out.append(line)
open(path, 'w', encoding='utf-8').write(''.join(out))
PYEOF
  meson_setup "$work/freetype-build" "$freetype_src" \
    --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize -Ddebug=false "${meson_lto[@]}" --default-library=static --prefer-static \
    -Dpng=disabled -Dbzip2=disabled -Dbrotli=disabled -Dharfbuzz=disabled \
    -Dzlib=system -Dtests=disabled -Derror_strings=false \
    -Dc_args="$cold_opt -ffunction-sections -fdata-sections"
  meson compile -C "$work/freetype-build"
  meson install -C "$work/freetype-build"
  sed -i 's|-L\${libdir} -lfreetype|\${libdir}/libfreetype.a|g' "$pc/freetype2.pc"

  # 3. Lean HarfBuzz (OpenType shaping only; no GLib/ICU/Graphite2/AAT/color/subset/raster/PNG; non-LTO on GCC due to -Wa,-mbig-obj)
  rm -rf "$work/hbbuild"
  meson_setup "$work/hbbuild" "$src/harfbuzz" \
    --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize -Ddebug=false "$hb_lto" --default-library=static --prefer-static \
    -Dgraphite2=disabled -Dglib=disabled -Dgobject=disabled -Dicu=disabled \
    -Dcairo=disabled -Dchafa=disabled -Dcoretext=disabled -Ddirectwrite=disabled \
    -Dgdi=disabled -Dfreetype=disabled -Draster=disabled -Dvector=disabled \
    -Dgpu=disabled -Dsubset=disabled -Dpng=disabled -Dzlib=disabled \
    -Dtests=disabled -Ddocs=disabled -Dbenchmark=disabled -Dutilities=disabled \
    -Dcpp_args="$cold_opt -ffunction-sections -fdata-sections -fno-rtti -fno-exceptions -DHB_NO_AAT -DHB_NO_COLOR -DHB_NO_SUBSET_LAYOUT"
  meson compile -C "$work/hbbuild"
  meson install -C "$work/hbbuild"
  sed -i 's|-L\${libdir} -lharfbuzz|\${libdir}/libharfbuzz.a|g' "$pc/harfbuzz.pc"

  # 4. libass with DirectWrite and our lean freetype/harfbuzz/win-iconv
  meson_setup "$work/assbuild" "$src/libass" \
    --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize -Ddebug=false "${meson_lto[@]}" --default-library=static --prefer-static \
    -Dfontconfig=disabled -Ddirectwrite=enabled -Drequire-system-font-provider=true \
    -Dasm=enabled -Dtest=disabled -Dcompare=disabled -Dprofile=disabled -Dfuzz=disabled -Dcheckasm=disabled \
    -Dc_args="$cold_opt -ffunction-sections -fdata-sections -DWINICONV_CONST= -I$prefix_win/include" \
    -Dc_link_args="-L$prefix_win/lib"
  meson compile -C "$work/assbuild"
  meson install -C "$work/assbuild"
  sed -i 's|-L\${libdir} -lass|\${libdir}/libass.a|g' "$pc/libass.pc"
  sed -i 's|[^ ]*libiconv\.a|\${libdir}/libiconv.a|g' "$pc/libass.pc"

  # 5. Minimal glslang (no SPIRV-Tools optimizer, no HLSL frontend; LTO on CLANG64, non-LTO on GCC 16 to avoid ICE in yyparse)
  rm -rf "$work/glslangbuild"
  cmake -S "$src/glslang" -B "$work/glslangbuild" -G Ninja \
    -DCMAKE_INSTALL_PREFIX="$prefix_win" \
    -DCMAKE_BUILD_TYPE=MinSizeRel \
    -DCMAKE_C_FLAGS_MINSIZEREL="$cold_opt -DNDEBUG" \
    -DCMAKE_CXX_FLAGS_MINSIZEREL="$cold_opt -DNDEBUG" \
    -DBUILD_SHARED_LIBS=OFF \
    -DENABLE_OPT=OFF -DALLOW_EXTERNAL_SPIRV_TOOLS=OFF \
    -DENABLE_HLSL=OFF \
    -DENABLE_GLSLANG_BINARIES=OFF -DENABLE_SPVREMAPPER=OFF \
    -DENABLE_CTEST=OFF -DBUILD_TESTING=OFF -DGLSLANG_TESTS=OFF \
    "${cmake_lto_args[@]}" \
    -DCMAKE_C_FLAGS="-ffunction-sections -fdata-sections $cxx_lto" \
    -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections -fno-rtti -fno-exceptions $cxx_lto"
  cmake --build "$work/glslangbuild"
  cmake --install "$work/glslangbuild"
  if "$lto_nm" -u "$prefix/lib/libglslang.a" 2>/dev/null | grep -Eqi '^[[:space:]]+U[[:space:]].*spvtools'; then
    echo "ERROR: libglslang.a still references spvtools!" >&2
    exit 1
  fi

  # 6. Minimal spirv-cross (HLSL+C API only in compiler dispatch; keep GLSL base structs for CompilerHLSL options; no MSL/CPP/Reflect/Util)
  spvc_src="$work/spirv-cross-src"
  prepare_worktree "$src/spirv-cross" "$spvc_src"
  python3 - "$spvc_src/spirv_cross_c.cpp" <<'PYEOF'
import sys
path = sys.argv[1]
txt = open(path, 'r', encoding='utf-8').read()
old = '#if SPIRV_CROSS_C_API_GLSL\n\t\tcase SPVC_BACKEND_GLSL:'
new = '#if 0\n\t\tcase SPVC_BACKEND_GLSL:'
assert old in txt, 'SPVC_BACKEND_GLSL dispatch not found'
open(path, 'w', encoding='utf-8', newline='\n').write(txt.replace(old, new, 1))
PYEOF
  rm -rf "$work/spvcbuild"
  cmake -S "$spvc_src" -B "$work/spvcbuild" -G Ninja \
    -DCMAKE_INSTALL_PREFIX="$prefix_win" \
    -DCMAKE_BUILD_TYPE=MinSizeRel \
    -DCMAKE_CXX_FLAGS_MINSIZEREL="$cold_opt -DNDEBUG" \
    -DSPIRV_CROSS_STATIC=ON -DSPIRV_CROSS_SHARED=OFF \
    -DSPIRV_CROSS_CLI=OFF -DSPIRV_CROSS_ENABLE_TESTS=OFF \
    -DSPIRV_CROSS_ENABLE_C_API=ON -DSPIRV_CROSS_ENABLE_HLSL=ON -DSPIRV_CROSS_ENABLE_GLSL=ON \
    -DSPIRV_CROSS_ENABLE_MSL=OFF -DSPIRV_CROSS_ENABLE_CPP=OFF \
    -DSPIRV_CROSS_ENABLE_REFLECT=OFF -DSPIRV_CROSS_ENABLE_UTIL=OFF \
    -DSPIRV_CROSS_EXCEPTIONS_TO_ASSERTIONS=OFF \
    "${cmake_lto_args[@]}" \
    -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections -fno-rtti $cxx_lto"
  cmake --build "$work/spvcbuild"
  cmake --install "$work/spvcbuild"
  cat > "$pc/spirv-cross-c-shared.pc" <<EOF
prefix=$prefix_win
exec_prefix=\${prefix}
libdir=\${prefix}/lib
includedir=\${prefix}/include/spirv_cross

Name: spirv-cross-c-shared
Description: C API for SPIRV-Cross
Version: 0.68.0
Libs: \${libdir}/libspirv-cross-c.a \${libdir}/libspirv-cross-hlsl.a \${libdir}/libspirv-cross-glsl.a \${libdir}/libspirv-cross-core.a $cpp_runtime
Cflags: -I\${includedir}
EOF

  # 7. libplacebo with D3D11 + minimal glslang and lightweight float-to-str (drops 184 KB libstdc++ Ryu tables)
  meson_setup "$work/plbuild" "$src/libplacebo" \
    --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize -Ddebug=false "${meson_lto[@]}" --default-library=static --prefer-static -Dauto_features=disabled \
    -Ddemos=false -Dd3d11=enabled -Dopengl=disabled -Dshaderc=disabled -Dglslang=enabled \
    -Dvulkan-sdk="$prefix_win" \
    -Dc_args="$cold_opt -ffunction-sections -fdata-sections -I$prefix_win/include -I$prefix_win/include/spirv_cross" \
    -Dcpp_args="$cold_opt -ffunction-sections -fdata-sections -fno-rtti -fno-exceptions -DHAS_STD_TO_CHARS_FP=0 -I$prefix_win/include" \
    -Dc_link_args="-L$prefix_win/lib" \
    -Dcpp_link_args="-L$prefix_win/lib"
  meson compile -C "$work/plbuild"
  meson install -C "$work/plbuild"

  # Strip any optional MSYS2 SPIRV-Tools / glslang fallback paths meson probed in $toolchain/lib.
  python3 - "$pc/libplacebo.pc" "$prefix_win/lib" "$msystem" <<'PYEOF'
import re, sys
pc_path, libdir = sys.argv[1], sys.argv[2]
text = open(pc_path, 'r', encoding='utf-8').read()
for bad in [
    r'\S*SPIRV-Tools(?:-opt)?\S*',
    r'\S*MachineIndependent\S*',
    r'\S*OSDependent\S*',
    r'\S*OGLCompiler\S*',
    r'\S*GenericCodeGen\S*',
]:
    text = re.sub(bad, '', text)
text = re.sub(r'[A-Za-z]:/[^ ]*/lib(glslang[^ ]*|SPIRV\.a)', rf'{libdir}/lib\1', text)
text = re.sub(r' +', ' ', text)
if sys.argv[3] == 'CLANG64':
    # Meson may omit these archives when only our local glslang is installed.
    for name in ('libglslang.a', 'libglslang-default-resource-limits.a'):
        archive = f'{libdir}/{name}'
        if archive not in text:
            text = re.sub(r'^Libs:.*$', lambda m: f'{m[0]} {archive}', text, flags=re.M)
open(pc_path, 'w', encoding='utf-8').write(text)
PYEOF

  # 8. Stub verbose terminate / demangler to avoid pulling libstdc++ cp-demangle.o or libc++abi cxa_demangle.cpp.obj
  cpp_stub_args=""
  if [[ "$msystem" == MINGW64 ]]; then
    cat > "$work/vterminate.cpp" <<'EOF'
#include <stdlib.h>
namespace __gnu_cxx { void __verbose_terminate_handler() { abort(); } }
EOF
    g++ -Os -fno-rtti -fno-exceptions -ffunction-sections -fdata-sections \
      -c "$work/vterminate.cpp" -o "$work/vterminate.o"
    cpp_stub_args="$(cygpath -m "$work/vterminate.o") -static-libgcc"
  else
    cat > "$work/demangle_stub.cpp" <<'EOF'
#include <stddef.h>
extern "C" char *__cxa_demangle(const char *, char *, size_t *, int *status) {
    if (status) *status = -2;
    return nullptr;
}
EOF
    clang++ -Oz -fno-rtti -fno-exceptions -ffunction-sections -fdata-sections \
      -c "$work/demangle_stub.cpp" -o "$work/demangle_stub.o"
    cpp_stub_args="$(cygpath -m "$work/demangle_stub.o")"
  fi

  # 9. mpv (vo=gpu-next + null, wasapi + null, version resource without icon; spirv-cross used only by libplacebo)
  meson_setup "$mpv_build" "$mpv_src" \
    --buildtype=minsize -Ddebug=false -Dbuild-date=true "${meson_lto[@]}" --prefer-static --wrap-mode=nofallback \
    -Dauto_features=disabled -Dcplayer=false -Dlua=disabled -Dwin32-threads=enabled -Dwasapi=enabled \
    -Dd3d11=enabled -Dshaderc=disabled -Dspirv-cross=disabled -Dd3d-hwaccel=enabled \
    -Dgl-win32=disabled -Dgl=disabled -Diconv=enabled -Dvector=enabled \
    -Dc_args="$cold_opt -ffunction-sections -fdata-sections -I$prefix_win/include" \
    -Dc_link_args="-L$prefix_win/lib -Wl,--gc-sections $icf_flag -Wl,-Map=$(cygpath -m "$mpv_build/link.map") $cpp_stub_args -static $prefix_win/lib/libiconv.a -lhwy -lbrotlidec -lbrotlicommon $prefix_win/lib/libjxl_cms.a -lntdll -luserenv $cpp_runtime"
else
  # Link the FFmpeg libraries built above and the MSYS2 static codec/rendering libraries.
  if [[ "$d3d11" == enabled ]]; then
    # MSYS2 names the static shader and SPIRV-Cross implementations differently.
    sed 's/-lshaderc_shared/-lshaderc_combined -lglslang -lMachineIndependent -lGenericCodeGen -lOSDependent -lSPIRV -lSPIRV-Tools-opt -lSPIRV-Tools -lstdc++/' /mingw64/lib/pkgconfig/shaderc.pc > "$pc/shaderc.pc"
    sed 's/-lspirv-cross-c-shared/-lspirv-cross-c -lspirv-cross-glsl -lspirv-cross-hlsl -lspirv-cross-msl -lspirv-cross-cpp -lspirv-cross-reflect -lspirv-cross-core -lstdc++/' /mingw64/lib/pkgconfig/spirv-cross-c-shared.pc > "$pc/spirv-cross-c-shared.pc"
    # pkgconf relocates prefixes relative to the .pc location. These two live outside MSYS2.
    sed -i "s|^prefix=.*|prefix=$(cygpath -m /mingw64)|" "$pc/shaderc.pc" "$pc/spirv-cross-c-shared.pc"
  fi
  meson_setup "$work/plbuild" "$src/libplacebo" --prefix="$prefix_win" --libdir=lib \
    --buildtype=minsize "${meson_lto[@]}" --default-library=static --prefer-static -Dauto_features=disabled \
    -Ddemos=false -Dd3d11="$d3d11" -Dopengl="$opengl" -Dshaderc="$d3d11" \
    -Dc_args="-I$(cygpath -m /mingw64/include/spirv_cross)"
  meson compile -C "$work/plbuild"
  meson install -C "$work/plbuild"
  meson_setup "$mpv_build" "$mpv_src" --buildtype=minsize "${meson_lto[@]}" --prefer-static --wrap-mode=nofallback -Dauto_features=disabled -Dcplayer=false -Dlua=disabled -Dwin32-threads=enabled -Dwasapi=enabled -Dd3d11="$d3d11" -Dshaderc="$d3d11" -Dspirv-cross="$d3d11" -Dd3d-hwaccel="$d3d11" -Dgl-win32="$opengl" -Dgl="$opengl" -Diconv=enabled -Dvector=enabled -Dc_args="-ffunction-sections -fdata-sections -I$(cygpath -m /mingw64/include/spirv_cross)" -Dc_link_args="-Wl,--gc-sections -static -static-libgcc ${shader_libs}-lhwy -lbrotlidec -lbrotlicommon -ljxl_cms -lntdll -luserenv -lstdc++"
fi

meson compile -C "$mpv_build"
"$strip_tool" -o "$output/libmpv-2.dll" "$mpv_build/libmpv-2.dll"
printf '%s\n' "$(cygpath -w "$output/libmpv-2.dll")"
