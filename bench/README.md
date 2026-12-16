# Benchmarks

Benchmark scripts. Each script says how to run it and what it measures.

## Peak memory while rendering: `memory.sh` (#13)

"Memory stays flat" is TandemCut's main promise (decision D10). This script checks it on macOS:

```sh
bench/memory.sh                    # both projects, 1, 10 and 60 minutes
bench/memory.sh 1 10               # the lengths you name: whole minutes, shortest first
PROJECTS=single bench/memory.sh    # one project: single or layered
```

It makes a 5-minute 1080p30 source once: `testsrc2` and a 440 Hz sine, H.264 at 12 Mbit/s. It also makes a 600×300 PNG with alpha. For each length, it renders two projects:

- **single**: 30-second clips cut from that source, with a cut every 30 seconds, on one track.
- **layered**: #22's project (#140). It has the same clips, and a picture in picture of other clips of the source on a second track (scaled to 0.4, turned 15°, at 0.8 opacity). The PNG shows in a corner for the whole length, and a caption shows every 4 seconds (150 in 10 minutes). It renders on the engine TandemCut picks by default: the GPU where the Mac has one, the CPU otherwise.

Each render runs under `/usr/bin/time -l`, which records the time, the maximum resident set size and the peak memory footprint. The footprint is what macOS counts against the process, compressed memory included. Results go to `bench/results/<date>-<commit>.json` and `.md`, which git ignores, and the table is printed.

The script fails when a run's maximum resident set size is:
- over `MAX_PEAK_MB` for the single project. By default this is 300 MB on a real Mac (#12) and 500 MB in a virtual machine (D10), which the script tells apart by `kern.hv_vmm_present`. It prints which limit it used.
- over `MAX_LAYERED_PEAK_MB` for the layered project: 500 MB by default, on any Mac (#22's "Done when").
- or more than `MAX_GROWTH_MB`, default 50, above the run of the same project before it (10 minutes against 1, 60 against 10).

CI runs it from `.github/workflows/bench.yml`, for both projects: 1 and 10 minutes on every push to `main`, and 1, 10 and 60 minutes weekly or by hand. Each run's table is in its job summary, and its results are in the `memory-benchmark` artifact.

### Which limit applies where

H.264 decodes differently on CI's virtual Mac and on a real Mac, so memory differs too.

| Where | H.264 decoding | Limit | Checked by |
|---|---|---|---|
| CI (`macos-latest`, a virtual M1) | in software (VideoToolbox is not used in a VM, #86) | under 500 MB (D10), and at most 50 MB more than the run before | `bench.yml`, on every push to `main` |
| A real Mac | VideoToolbox, with software for the seek at each cut | under 300 MB (#12), and at most 50 MB more than the run before | by hand: `bench/memory.sh`, or the render crate's ignored test `ten_minutes_of_1080p_with_20_cuts` |

### Numbers

**A real Mac:** Apple M1 Pro, 8 cores, 16 GB, macOS 27.2.1, commit `2a8cba4`.

| Minutes | Cuts | Frames | Time | Speed | Peak memory |
|---|---|---|---|---|---|
| 1 | 1 | 1800 | 9.6 s | 188 fps, 6.2× real time | 172 MB |
| 10 | 19 | 18000 | 95.8 s | 188 fps, 6.3× real time | 211 MB |
| 60 | 119 | 108000 | 567.5 s | 190 fps, 6.3× real time | 221 MB |

Peak memory rises by 39 MB from 1 to 10 minutes, and by 10 MB from 10 to 60. It levels off, so it is not a leak. Repeated 1-minute runs varied from 172 to 188 MB.

**CI:** Apple M1 (Virtual), 3 cores, macOS 26.7.3.

| Minutes | Cuts | Frames | Time | Speed | Peak memory |
|---|---|---|---|---|---|
| 1 | 1 | 1800 | 10.7 s | 169 fps, 5.6× real time | 114 MB |
| 10 | 19 | 18000 | 105.8 s | 170 fps, 5.7× real time | 117 MB |

CI's 60-minute numbers come with the first weekly or hand-started run.

**The layered project**, measured by hand on the M1 Pro in #139's review (before this script rendered it): 10 minutes, 18000 frames in 92.1 s on the GPU (195 fps, 6.5× real time), peak 298 MiB. CI's numbers come with its first run of the layered project.

### A leak makes it fail

With 16 KB leaked per rendered frame (draft PR #96), the script failed on both machines:
- on CI, 399 MB for 10 minutes against 143 MB for 1;
- on the M1 Pro, 358 MB against 211 MB.

Leaked pages that are never touched again get compressed by macOS and leave the resident set, so a leak shows less than its size there. The peak footprint still counts them.
