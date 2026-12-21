# Benchmarks

`scripts/benchmark.py` measures how fast a database app opens a SQLite file and how
much memory it holds afterwards. It runs on Windows and needs only Python 3.

```sh
cargo build --release -p castordb-ui
python scripts/benchmark.py                 # CastorDB, 5 runs + 1 cold run
python scripts/benchmark.py -- "C:/path/to/other.exe" {db}
```

The script generates `target/benchmark/orders-1000000.db`, one `orders` table with
1,000,000 rows (about 75 MB), and passes its path wherever the command says `{db}`. Each
run:

1. starts the command and times it until a visible window with a title appears;
2. waits 5 seconds (`--settle`) for the app to settle;
3. reads the private bytes and working set of the process and all its children, since
   Electron and Java apps run several processes;
4. kills the process tree.

The first run is reported on its own because the OS file cache is still cold. The
summary gives the median of the other runs, and the JSON output keeps every raw value.

Limits: "window visible" is when a titled window is shown, which can be a splash screen
for some apps. The time to the first row of a large query is not measured yet.

## Results

AMD Ryzen 7 5800X, 32 GB RAM, NVIDIA GeForce RTX 5070, Windows 11 Pro, 2026-12-21.

| App | Version | Executable | Startup (first / median) | Private memory | Working set |
| --- | --- | --- | --- | --- | --- |
| CastorDB | develop `7fc4428` | 70 MiB | 0.89 s / 0.74 s | 211 MiB | 168 MiB |
