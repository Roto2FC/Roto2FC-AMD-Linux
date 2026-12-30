# Roto2FC AMD Linux 0.2

An unofficial build of PengVIn (`rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b` on Radicle) that takes work off the CPU. All credit for the port goes to lobo and the PengVIn contributors. This is not made or supported by them, so please don't report its bugs to them.

It contains no game files. You need your own copy of the game.

**Still a test version.** It is made on one PC (14600KF, RX 9070 XT, 32 GB RAM at 3200, CachyOS), and so far one other person has tried 0.1.

## Results

Same benchmark, 1440p, Series X settings, no frame generation:

| | Average | 1% low |
|---|---|---|
| PengVIn 0.3.3 | 45.5 | 26.0 |
| Roto2FC | 59.6 | 33.6 |

Each figure is the mean of two runs. Ours were measured on 0.1, one on its default settings and one with a few options changed. 0.2 changes the launcher, the languages and the benchmark, nothing meant to change the frame rate. Your numbers will be different.

## New in 0.2

- New look for the launcher and the loading screen.
- English and Spanish: it asks the first time, and the launcher, the in-game page and our options follow it.
- The built-in benchmark (F6) could stop halfway: fixed at the pistol reload, the C4, getting into the car and the fast drive. If it still stops, it should show what it measured and why.
- No Christmas theme.

## What changes

Based on PengVIn's code from 24 December 2026, with some later fixes.

All of this is on from the start:

- Simulation work is kept on the fast cores, and handed out with less waiting between threads.
- Part of the title's jobs run as native code.
- Textures are decoded straight into the title's memory, and spread over several frames when you aim, so they can take a moment longer to sharpen.
- Cheaper character matrices, sound reverb and burning-object masks.

Two more are on too, and these are **not 100% the same as the original**:

- `title.fast_simulation` (PengVIn's own, off there by default): people, cars and sounds that are far away or out of sight update less often.
- `title.haste_detail`: less detail while you drive fast through busy areas.

With those two off, the same benchmark gave 49.6 / 29.8. You can turn them off in the settings.

The built-in updater is disabled, so it can't replace this build with the official one, and no reports are sent to PengVIn's authors.

## Install

You need what PengVIn needs: Linux, a CPU with AVX2 and an AMD RDNA 2, 3 or 4 card. PengVIn itself doesn't have to be installed.

```sh
curl -LO https://github.com/Roto2FC/Roto2FC-AMD-Linux/releases/download/v0.2/Roto2FC-AMD-Linux-0.2.tar.zst
tar xf Roto2FC-AMD-Linux-0.2.tar.zst
cd Roto2FC-AMD-Linux-0.2
./install.sh
```

It goes in its own folder, `~/.local/share/Roto2FC`. If you have PengVIn, it reads the game folder from it and copies your saves. It never writes to PengVIn's folders. The first start prepares its own drivers and shaders, which takes a while.

Remove it with `./install.sh --uninstall`.

## Licence

GPL-3.0-or-later, like PengVIn. The full source is in this repository. See `LICENSE` and `THIRD-PARTY.md`.
