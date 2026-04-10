#!/bin/bash
set -e

# Compile the Rust code into a C-compatible dynamic library
echo "Compiling Rust FFI library..."
cargo build --release 

# Depending on the OS, the library name changes
OS=$(uname)
if [ "$OS" = "Darwin" ]; then
    cp target/release/libpolkadot_rust_ffi.dylib ./
elif [ "$OS" = "Linux" ]; then
    cp target/release/libpolkadot_rust_ffi.so ./
fi

echo "Rust FFI library compiled successfully."
echo "You can now run 'go run main.go'"