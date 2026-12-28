# Benchmark

This directory generates Blood's CLI-suite corpus, checks output, and times a completed lane.

The first lane in progress is `bgrep`. Later tools will add `bench/<tool>/workloads.json` and keep using the same corpus generator.

Each lane eventually times two local implementations: a close port and a fast implementation. Today the runner supports `bgrep-rs` and `bgrep-rs-port` for the `bgrep` lane.

## Requirements

- Linux is the intended benchmark OS
- Python 3
- The lane's rival: `rg` for `bgrep`
- Optional: the Blood tool itself, a CPU-tuned rival named by `--rg-v3`, and `perf` on a machine with a PMU

## Generate the corpus

```sh
python3 bench/gen_corpus.py bench/corpus
```

The script writes the full `cli-suite-corpus-v3` set: `log50m.txt`, `tree/`, JSON, TSV, CSV, the diff pair, and `nums500k.txt`. It fails if `log50m.txt` or `tree/` does not match the published pins.

Compiler-tree searches need a `compiler/` directory. Pass it with `--compiler`.

## Run the `bgrep` lane

Build both Rust implementations first:

```sh
cargo build --release --workspace
```

Then:

```sh
python3 bench/run.py \
  --tool bgrep \
  --corpus bench/corpus \
  --compiler /path/to/compiler \
  --bgrep-rs target/release/bgrep-rs \
  --bgrep-rs-port target/release/bgrep-rs-port \
  --rg rg \
  --bgrep bgrep
```

Useful options:

| Option | Meaning |
|---|---|
| `--tool bgrep` | Which lane to run. Only `bgrep` is implemented today |
| `--parity-only` | Check output and exit codes, do not time |
| `--runs 10` | Measured runs per binary |
| `--warmup 3` | Warmup runs per binary |
| `--sample-hz 100` | Monitor samples per second |
| `--keep-samples` | Store the 100 Hz samples in `results.json` |
| `--out bench/out` | Where JSON and Markdown reports go |

The runner sets `LC_ALL=C`. It times a command only after that command matches the rival's exit code and stdout.

Each timed command is a subprocess with a known PID. A monitor samples that PID about 100 times per second. The report gives mean and standard deviation.

When `bgrep-rs-port` is built, the runner times that binary in the same lane under its own column (unless omitted).

## Reports

A successful run writes:

- `bench/out/results.json` — means, standard deviations, resource counters, and parity hashes
- `bench/out/results.md` — the same tables for reading

Do not commit generated corpora or local timing output. They depend on the machine.
