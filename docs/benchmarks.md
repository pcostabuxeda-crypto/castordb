# Benchmarks

`scripts/benchmark.py` measures how fast a database app opens a SQLite file and how
much memory it holds afterwards. It runs on Windows and needs only Python 3.

```sh
cargo build --release -p castordb-ui
python scripts/benchmark.py --settle 10 --version "0.5.0" --out docs/benchmarks/castordb.json
python scripts/benchmark_cards.py           # redraws docs/assets/benchmarks.svg
```

Other apps take the same options plus `--name`, `--size` (the install folder) and the
command after `--`:

| App | Command after `--` |
| --- | --- |
| DBeaver | `%LOCALAPPDATA%/DBeaver/dbeaver.exe -con "driver=sqlite\|database={db}\|name=bench\|connect=true\|save=false"` |
| Beekeeper Studio | `"%LOCALAPPDATA%/Programs/Beekeeper Studio/Beekeeper Studio.exe" {db}` |
| DB Browser for SQLite | `"C:/Program Files/DB Browser for SQLite/DB Browser for SQLite.exe" {db}` |

HeidiSQL cannot open a SQLite file from its command line. Save a SQLite session for the
file first, then pass `"C:/Program Files/HeidiSQL/heidisql.exe" -d=<session name>`.

The script generates `target/benchmark/orders-1000000.db`, one `orders` table with
1,000,000 rows (about 75 MB), and passes its path wherever the command says `{db}`. Each
run:

1. starts the command and times it until a visible window with a title appears;
2. waits `--settle` seconds (5 by default, 10 for the published results);
3. reads the private bytes and working set of the process and all its children, since
   Electron and Java apps run several processes;
4. kills the process tree.

The first run is reported on its own because the OS file cache is still cold. The
summary gives the median of the other runs. `docs/benchmarks/*.json` keeps every raw
value, and `scripts/benchmark_cards.py` draws the README cards from those files.

Limits: "window visible" is when a titled window is shown. Electron apps such as
Beekeeper Studio show their window before the content loads, so their startup looks
shorter than the time until they are usable. The time to the first row of a large query is not measured yet.

## Results

CastorDB measures its default software renderer (tiny-skia). Run it with
`ICED_BACKEND=wgpu` to measure the GPU renderer. On a maximized 2560×1440 window,
150 scroll steps through the results grid took 1.3 s of CPU in software and 0.03 s on
the GPU. Both renderers use no CPU when idle.

AMD Ryzen 7 5800X, 32 GB RAM, NVIDIA GeForce RTX 5070, Windows 11 Pro, 2026-12-21.
The CastorDB software renderer was measured again on 2026-12-22 with v0.5.0.

| App | Version | Startup (first / median) | Private memory | Working set | Size on disk |
| --- | --- | --- | --- | --- | --- |
| CastorDB, software renderer (default) | 0.5.0 | 0.12 s / 0.11 s | 12 MiB | 31 MiB | 76 MiB |
| CastorDB, GPU renderer | 0.4.0 + develop `7fc4428` | 1.93 s / 0.76 s | 211 MiB | 168 MiB | 70 MiB |
| DBeaver | 26.3.0 CE | 4.40 s / 4.44 s | 501 MiB | 641 MiB | 197 MiB |
| Beekeeper Studio | 6.3.5 | 0.61 s / 0.61 s | 1068 MiB | 1209 MiB | 1193 MiB |
| DB Browser for SQLite | 3.13.1 | 0.71 s / 0.57 s | 29 MiB | 66 MiB | 47 MiB |
| HeidiSQL | 12.23 | 0.78 s / 0.79 s | 27 MiB | 59 MiB | 85 MiB |
