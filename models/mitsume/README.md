# Mitsume v1 nano worker (#523)

Only the five runtime files from revision 439969321d08f1a198bb0ce77cb933d98b35bd3f
are fetched at **build** time by scripts/stage-mitsume.ps1. The engine and
staging script share runtime.sha256. The model is local and the worker has
no download path. See NOTICES.txt for upstream terms.

## Build provenance

The adapter in worker.rs is derived from Sakura conversion lab v2. The binary
accepts no options and opens only the adjacent nano directory. To rebuild,
use the following inputs in an empty temporary directory.

1. Extract sizumita/mitsume-engine 2eb502377e1b4fcb04fdd3fa20f801dca2b86772.
   Populate third_party/ggml with ggml-org/ggml 4b326040f9303c302abf1ab9703261be2286b167.
   Preserve the upstream Cargo.lock (SHA-256 bc28270a236dd1b5eebfb6e35a62001cb10c8f8969ea688917e7e85f07a9b374).
2. Copy worker.rs to crates/mitsume-ggml/src/bin/sakura_nano_worker.rs.
   Use Rust 1.96.0 and x64 MSVC with Ninja. Map the scratch root to a drive
   letter to avoid embedding account paths in native assertions.
3. Set CC and CXX to cl, CL to `/utf-8 /arch:AVX2`, CMAKE_GENERATOR to Ninja,
   CMAKE_TOOLCHAIN_FILE to msvc.cmake's absolute path, LINK to
   `/DEFAULTLIB:advapi32.lib /PDBALTPATH:%_PDB%` and RUSTFLAGS to
   `--remap-path-prefix=<home>=build -C strip=symbols`.
4. Run `cargo build --locked --offline --release -p mitsume-ggml --bin sakura_nano_worker`
   with a prepopulated package cache. Check the new executable and notices,
   refresh its pin and run the staged nano_worker_navigation_commits_whole_reading test.
   Binary hashes are build-specific.

The upstream lock has three serde_json 1.0.151 findings (RUSTSEC-2026-0649,
0650 and 0659) and yanked serde 1.0.229 family entries. The worker takes
bounded UTF-8 lines, never JSON over IPC. Only pinned local model files are
decoded, with no raw_value feature or boolean map keys. Recheck reachability
and lock age before changing any of those inputs. The ONNX worker has its
own independent binary protocol and dependencies.
