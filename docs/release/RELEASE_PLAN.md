# DeskTuk 1.0 release plan

## Decision

**Keep developing DeskTuk. Hold 1.0 until the checks below pass.** Fast Find meets the search target on this machine, including the 200,000-name stress test. The next decision depends on keyboard response, watch reliability and daily use on Windows.

## Candidate evidence

Windows x64 MSVC release build, formatting and Clippy with warnings denied passed. The suite passed 93 tests. Three existing opt-in tests were ignored. The three benchmark tests ran separately and passed. The orchestrator must run the registry test outside the sandbox.

Fast Find indexes names and paths in memory. The measurements below use 192 calls per dataset, including successive prefixes and misses. Build time excludes synthetic file creation. Memory is the process private-byte increase over the pre-index baseline. Search timings cover ranking and returning up to 100 results, excluding window creation, rendering and the Windows message queue.

| Dataset | Entries | Build | Private memory | Median per letter | p95 per letter | New file |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Generated tree | 100,100 | 138 ms | 31.9 MiB | 0.96 ms | 3.88 ms | 34.08 ms |
| Six real folders, read-only | 28,971 | 364 ms | 10.3 MiB | 0.51 ms | 1.75 ms | No change observed |
| In-memory stress | 200,000 | 121 ms | 44.9 MiB | 1.52 ms | 7.96 ms | No filesystem |

A folder that disappears, or is not there when DeskTuk starts, leaves the results and returns within about two seconds of coming back. An automated test covers this with a deleted and recreated folder. Real drives still need a check: an added folder on a USB drive is held open, so Windows may refuse "Safely remove" while DeskTuk runs.

The generated file timing includes creation, notification, index update and a search confirming the new path. The real scan watched all six roots. It never wrote a probe or printed names. The complete benchmark took 21.28 seconds. Repeat with realistic mixed names, populated recent history, uncached folders and a busy machine.

## Ordered release gates

1. **Validate the source.** On a dedicated Windows machine, run the commands below. Require a clean full suite including the registry test. Check worker shutdown and cancellation under repeated startup and exit.
2. **Verify Fast Find.** Run the ignored benchmarks in an isolated build folder. Require p95 below 16 ms, indexing within a few seconds and additions visible within one second. Exercise rename, delete, hidden attributes, junctions, bulk copies, disconnected drives and watch recovery. Confirm idle CPU returns to baseline. Measure hotkey to visible window below 100 ms. Repeat with a conflicting hotkey and use the menu fallback.
3. **Verify the interface.** On Windows 10 and 11, cover both languages, mixed monitor scaling and every dock edge. Test keyboard navigation, Explorer selection and folder browsing. Switch views with nested groups and Recent entries, then restart. Require identical references and saved positions. Check circle drag, focus, Win+D, taskbar recovery, Explorer restart, login and disabled startup. Verify that a damaged config cannot be overwritten. Use disposable files for destructive scenarios.
4. **Package.** Follow the installer guide with the approved Inno Setup compiler. Build the x64 application and per-user installer in a clean staging directory. Test clean install, upgrade from 0.1.0, uninstall and reinstall in a disposable Windows profile. Require preserved user files and configuration, working shortcuts and no orphaned startup registration.
5. **Sign and verify.** The publisher supplies the signing certificate through its secure signing environment. Sign the application before packaging, then sign the installer. Use SHA-256 and a trusted timestamp. Verify both signatures and certificate chains on a separate Windows machine. Regenerate the installer SHA-256 sidecar after signing and repeat the installation checks on the exact signed artifact.
6. **Release decision.** Require all gates and a supervised daily-use trial. Hold the release if search is slow, files go stale or a view loses references. Drop the project if repeated fixes cannot produce reliable search and browsing on the target PC.

## Reproduction

Run from the repository root in an MSVC developer shell. The generated benchmark requires a dedicated temporary directory inside the worktree. The real-folder run is opt-in.

    cargo fmt --check
    cargo clippy --release --locked -- -D warnings
    cargo test --release --locked
    cargo build --release --locked
    $env:TEMP = (New-Item -ItemType Directory -Path ./target-fast-find2 -Force).FullName
    $env:TMP = $env:TEMP
    cargo test --release --locked find::benchmark -- --ignored --nocapture --test-threads=1

The signed installer, physical checks and full outside-sandbox suite are pending. See the [installer guide](../../installer/README.md) and [user guide](../user-guide.md).
