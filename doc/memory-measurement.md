# Measure the memory

The value to compare is the RSS (resident set size): the memory that the process holds in RAM.
`VmHWM` is the highest RSS since the start of the process.

## In Zed

1. Open the projects in one Zed window, for example `lokal-drive` and `hardening`
   (`File > Add Folder to Project`).
2. Use the editor for some minutes: Go to Definition, Find References. The server indexes a
   dependency the first time that a path names it.
3. Read the memory of the server:

   ```bash
   grep --extended-regexp 'VmRSS|VmHWM' "/proc/$(pgrep --newest --full 'zed-lite-lsp$')/status"
   ```

4. Read the memory of Zed: add the RSS of all the Zed processes.

   ```bash
   ps -C zed-editor,zed -o rss= | awk '{ sum += $1 } END { print sum " kB" }'
   ```

There is one server process for each Zed window. With two windows, add the two values.

## On the command line

`zed-lite-lsp index` indexes folders like the server does, then prints the RSS:

```bash
zed-lite-lsp index ~/Documents/dev/lokal-drive ~/Documents/dev/hardening
```

| Option | What it does |
|---|---|
| (none) | Indexes the roots only. This is the memory at the start. |
| `--walk` | Goes to the definition of each name of each `use` item. This indexes the dependencies that the code uses, like a long session in the editor. |
| `--deps` | Indexes all the dependencies of `Cargo.lock`. This is the worst case: the server never does it. |

## Results

Measured on 2026-12-10, release build, with `lokal-drive` (51 files) and `hardening` (2 files)
as two roots of one process.

| Case | RSS | Time |
|---|---|---|
| Roots indexed (server over stdio) | 18 MB | 0.09 s |
| 230 definitions over stdio, 37 dependencies indexed | 75 MB | 3 s |
| `index --walk`: 1278 names, 37 dependencies | 75 MB | 6 to 19 s |
| `index --deps`: all 310 dependencies | 344 MB | 15 s |

| Request (warm server) | Time |
|---|---|
| Go to Definition | a few ms |
| Find References of `new` (684 occurrences of the name) | 0.5 s |
| First request that indexes a large dependency (`gtk4`) | 1.8 s |

Compared with the other setups:

| Setup | RSS |
|---|---|
| Zed + rust-analyzer | about 2.7 GB |
| IntelliJ + Lite | about 1.5 GB |
| Zed (355 MB) + zed-lite-lsp (18 to 75 MB) | about 0.37 to 0.43 GB |

The value of Zed alone comes from an earlier measurement. Measure it again in your setup with
the steps of [In Zed](#in-zed).
