# core_only_cpp

Minimal C host that calls the `libkylindriver` C ABI directly — no language
wrapper. It lists the compiled-in providers, connects a WebDAV account, then
puts / gets / lists / deletes one item.

## Build

From this directory, after building the core:

```bash
python ../../scripts/build.py build

cmake -S . -B build
cmake --build build
```

`CMakeLists.txt` defaults `KD_LIBRARY_DIR` to the build tree's
`build/<os-arch>/release/lib/`; pass `-DKD_LIBRARY_DIR=<dir>` for a `debug`
config or a different tree.

On Windows with Visual Studio, run the commands from a Developer PowerShell so
`cl.exe` is on `PATH`.

## Run

```bash
./build/kylindriver_core_only ./data https://nas.example/dav/ alice app-password
```

The example prints the packed ABI version and the chooser rows, then performs
one local-first write and read. `kd_put` and `kd_delete` return before the
network upload; the sync worker flushes in the background.
