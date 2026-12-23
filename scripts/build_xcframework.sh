#!/bin/zsh
set -e
cd -P "$(dirname "$0")/.."
ROOT="$PWD"
export ROOT
CORE="$ROOT/core"
ART="$ROOT/Artifacts"
mkdir -p "$ART"
cd "$CORE"
CARGO="${CARGO:-$HOME/.cargo/bin/cargo}"
# Deployment targets match Package.swift; the default is the current SDK's version.
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"
# Release binaries carry no local machine paths: remap Rust debug info and the C compiler's
# file names to the project root, Cargo registry and toolchain roots.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$ROOT=/youtube-tv-core --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME/.cargo=/cargo -ffile-prefix-map=$ROOT=/youtube-tv-core -ffile-prefix-map=$HOME/.rustup=/rustup"
# Stripping the release build's host proc-macro dylibs on this toolchain misaligns their
# LINKEDIT string pool (dlopen fails with "mis-aligned LINKEDIT string pool"). Keep the host
# build unstripped; the target keeps its normal strip, and the remaps keep it path-free.
STRIP_HOST=(--config 'profile.release.build-override.strip="none"')
# Explicit targets keep RUSTFLAGS off the host proc macros and build scripts: an explicit
# --target applies the remap only to the target crate graph, not to the host build.
"$CARGO" "${STRIP_HOST[@]}" build --release --target aarch64-apple-darwin
"$CARGO" "${STRIP_HOST[@]}" build --release --target aarch64-apple-ios
"$CARGO" "${STRIP_HOST[@]}" build --release --target aarch64-apple-ios-sim
# Intel simulator slices: a generic tvOS/iOS Simulator build on an Intel Mac links x86_64.
"$CARGO" "${STRIP_HOST[@]}" build --release --target x86_64-apple-ios
rm -rf "$ART/YouTubeTVCore.xcframework"
xcodebuild -create-xcframework \
  -library target/aarch64-apple-ios/release/libyoutube_tv_core.a -headers include \
  -library target/aarch64-apple-ios-sim/release/libyoutube_tv_core.a -headers include \
  -library target/aarch64-apple-darwin/release/libyoutube_tv_core.a -headers include \
  -output "$ART/YouTubeTVCore.xcframework" >/dev/null
# Bundle the notices and license texts in the archive so a consumer has them.
mkdir -p "$ART/YouTubeTVCore.xcframework/Notices"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$ROOT/LICENSE" "$ART/YouTubeTVCore.xcframework/Notices/"
cp "$ROOT"/third_party/notices/* "$ROOT"/third_party/ureq/LICENSE-* "$ART/YouTubeTVCore.xcframework/Notices/"
python3 - <<'PY'
import glob, os, plistlib, shutil, struct, subprocess, tempfile
root = os.environ['ROOT']
art = os.path.join(root, 'Artifacts', 'YouTubeTVCore.xcframework')
def patch_archive(source, destination, platform):
    work = tempfile.mkdtemp()
    subprocess.run(['ar', '-x', source], cwd=work, check=True)
    for path in glob.glob(os.path.join(work, '*.o')):
        data = bytearray(open(path, 'rb').read())
        if len(data) < 32:
            continue
        if struct.unpack_from('<I', data, 0)[0] != 0xfeedfacf:
            continue
        ncmds = struct.unpack_from('<I', data, 16)[0]
        offset = 32
        for _ in range(ncmds):
            if offset + 8 > len(data):
                break
            cmd, cmdsize = struct.unpack_from('<II', data, offset)
            if cmdsize < 8 or offset + cmdsize > len(data):
                break
            if cmd == 0x32:
                struct.pack_into('<I', data, offset + 8, platform)
            elif cmd == 0x25:
                struct.pack_into('<I', data, offset, 0x2F)
            offset += cmdsize
        open(path, 'wb').write(data)
    subprocess.run(['ar', '-rcs', destination] + glob.glob(os.path.join(work, '*.o')), check=True)
    shutil.rmtree(work, ignore_errors=True)
for name in ['tvos-arm64', 'tvos-arm64-simulator']:
    os.makedirs(os.path.join(art, name), exist_ok=True)
patch_archive(os.path.join(root, 'core/target/aarch64-apple-ios/release/libyoutube_tv_core.a'),
              os.path.join(art, 'tvos-arm64/libyoutube_tv_core.a'), 3)
patch_archive(os.path.join(root, 'core/target/aarch64-apple-ios-sim/release/libyoutube_tv_core.a'),
              os.path.join(art, 'tvos-arm64-simulator/libyoutube_tv_core.a'), 8)
# The simulator slices are universal: arm64 for Apple silicon and x86_64 for Intel Macs. Patch
# the Intel archive the same way, then lipo the two into one archive per simulator platform.
intel_ios = os.path.join(root, 'core/target/x86_64-apple-ios/release/libyoutube_tv_core.a')
# The x86_64-apple-ios objects already carry the iPhoneOS platform tag, so the iOS-simulator
# copy needs no patch; the tvOS-simulator copy is retagged like the arm64 one.
shutil.copyfile(intel_ios, os.path.join(art, 'ios-arm64-simulator/intel.a'))
patch_archive(intel_ios, os.path.join(art, 'tvos-arm64-simulator/intel.a'), 8)
for name in ['ios-arm64-simulator', 'tvos-arm64-simulator']:
    subprocess.run(['lipo', '-create', os.path.join(art, name, 'libyoutube_tv_core.a'),
                    os.path.join(art, name, 'intel.a'), '-output', os.path.join(art, name, 'libyoutube_tv_core.a')], check=True)
    os.remove(os.path.join(art, name, 'intel.a'))
# The directories were created by the patch above; copy headers beside the archives.
for name in ['tvos-arm64', 'tvos-arm64-simulator']:
    shutil.copytree(os.path.join(art, 'ios-arm64/Headers'), os.path.join(art, name, 'Headers'), dirs_exist_ok=True)
plist = os.path.join(art, 'Info.plist')
with open(plist, 'rb') as f:
    data = plistlib.load(f)
# xcodebuild wrote the simulator entries from the arm64-only archives; a simulator entry is
# universal once the lipo step above has run.
for entry in data['AvailableLibraries']:
    if entry.get('SupportedPlatformVariant') == 'simulator':
        entry['SupportedArchitectures'] = ['arm64', 'x86_64']
data['AvailableLibraries'] = [x for x in data['AvailableLibraries'] if not x['LibraryIdentifier'].startswith('tvos-')]
for identifier, platform, variant in [('tvos-arm64', 'tvos', None), ('tvos-arm64-simulator', 'tvos', 'simulator')]:
    architectures = ['arm64', 'x86_64'] if variant else ['arm64']
    entry = {'BinaryPath': 'libyoutube_tv_core.a', 'HeadersPath': 'Headers', 'LibraryIdentifier': identifier,
             'LibraryPath': 'libyoutube_tv_core.a', 'SupportedArchitectures': architectures, 'SupportedPlatform': platform}
    if variant:
        entry['SupportedPlatformVariant'] = variant
    data['AvailableLibraries'].append(entry)
with open(plist, 'wb') as f:
    plistlib.dump(data, f)
PY
echo "Wrote $ART/YouTubeTVCore.xcframework"
