#!/bin/sh
# Builds the library and its Swift side for what Xcode is building. Xcode runs this before it compiles the app.
set -e
cd "$SRCROOT/../.."
# Xcode starts with none of the shell's settings
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:/opt/homebrew/bin:/usr/bin:$PATH"
# Parts of the build run on the Mac itself, also when the app is for an iPhone. Each finds its own SDK without this
unset SDKROOT

case "$PLATFORM_NAME" in
    iphoneos) target=aarch64-apple-ios ;;
    iphonesimulator) target=aarch64-apple-ios-sim ;;
    macosx) target=aarch64-apple-darwin ;;
esac
cargo build --quiet --release --package example-library --target "$target"

out=target/xcode
mkdir -p "$out/$PLATFORM_NAME"
cp "target/$target/release/libexample_library.a" "$out/$PLATFORM_NAME/"
# For the Mac itself, so without the deployment target that belongs to the app
env -u IPHONEOS_DEPLOYMENT_TARGET cargo run --quiet --package example --bin swift-bindings -- \
    --swift-sources --headers "$out/$PLATFORM_NAME/libexample_library.a" "$out"
# The Swift side of each part looks for its C side in a module of that name
for part in example_libraryFFI say_soFFI; do
    echo "module $part { header \"$part.h\" export * }"
done > "$out/module.modulemap"
