First test version, based on PengVIn. Unofficial: please don't report its bugs to PengVIn.

Same benchmark, 1440p, Series X settings, no frame generation (average / 1% low):

- PengVIn 0.3.3: 45.5 / 26.0
- Roto2FC 0.1: 58.5 / 34.7

It has only been tested on one PC (14600KF, RX 9070 XT, CachyOS). Two of the options that are on are not 100% the same as the original; the README says which ones and how to turn them off.

Needs Linux, a CPU with AVX2 and an AMD RDNA 2, 3 or 4 card, plus your own copy of the game.

```sh
tar xf Roto2FC-AMD-Linux-0.1.tar.zst
cd Roto2FC-AMD-Linux-0.1
./install.sh
```
