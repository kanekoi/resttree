<p align="center"><img src="res/icon.png" width="160" alt="resttree icon: a folder whose front is a treemap"></p>

# resttree

Shows what fills your disk, at once. A native Windows program in Rust: folder tree, file types, treemap, file search and CSV export
in one exe of 1 MB, without a runtime. It works like WizTree, only much faster.

![resttree](res/screenshot.png)

## Speed

Drive C: of a laptop (Core i5-8250U, 256 GB NVMe SSD) with 1.46 million files in 275,000 folders. Both programs with administrator rights and the same
switches, taking turns, timed from process start to exit while other programs used about half of the processor:

| | WizTree 4.34 | resttree |
|---|---|---|
| Scan of a drive that was scanned a short while ago (see below) | 9.3 s, 8.9 s | **0.52 s, 0.57 s** |
| First scan of the drive | 9.3 s, 8.9 s | **4.2 s, 3.9 s** |
| Scan and a CSV file with all 1.7 million rows | 15.0 s | **1.1 s** |
| Window frame on the screen (median of 5) | 1731 ms | **48 ms** |
| Most memory used | 800 MB | **273 MB** |

The first scan has to read the whole file table, and on that drive the table alone takes about 3 seconds to read, whatever program does it.

**How long a scan stays "a short while ago"** depends on Windows: its change journal keeps only the latest 32 MB of changes. On a quiet PC that should be much
longer, but on the laptop above, while several programs were being compiled, it was only 25 minutes. After that the next scan is a first scan again. A larger journal (here 1 GB at
most) makes the fast scans last about 30 times longer. It is a setting of Windows, so resttree does not touch it; as administrator:

```
fsutil usn createjournal m=1073741824 a=134217728 C:
```

**Checked against WizTree:** of 1,771,604 entries, 1,766,662 agreed in size, allocated size, attributes and folder totals. Most of the rest are hard links whose
space WizTree books under another of their names, folders that contain such links, and files that changed between the two scans.

## Use

Start `resttree.exe`. It asks for administrator rights, because only an administrator may read the NTFS file table. Say no and it still works,
through a parallel folder walk: fast for a folder, slower for a whole drive.

- **Tree View**: folders and files by size, file types, treemap. Click a block to find it in the tree, double click to zoom in, Backspace to go back.
- **File View**: the largest files, filtered while you type: `*.mp4`, `report|invoice`, `>100m`, `!backup`, `a>=1g`, `>today-7`, `\downloads\`.
- Right click: open, show in Explorer, copy path, export, delete to the Recycle Bin (it asks first).
- `F5` reads what changed, `Ctrl+F5` reads the whole file table again, `Ctrl+F` goes to the search.

Open it without the rights prompt from now on (asks one last time, adds a Start menu entry; `/uninstall` takes it back):

```
resttree /install
```

Command line, with WizTree's switches:

```
resttree "C:" /export="files.csv" /admin=1 [/filter="*.mp4"] [/exportfolders=0] [/sortby=2] [/exportmaxdepth=2]
resttree /help
```

## How it is so fast

1. **First scan of a drive.** It reads the NTFS file table itself (`$MFT`), not the folders. The table's own bitmap says which records are in use, and only
   those clusters are read: 32 requests in flight, past the file cache, and parsed by all processors while the next ones arrive.
2. **Every later scan.** The result is kept in a snapshot. NTFS's change journal says which files changed since; only their records are read again. Files that
   stay open while they grow are noted in the journal only once, so they are remembered and read every time.
3. **One flat array.** The tree is numbered breadth first: a folder's children are one block of memory and parents come first. Adding up 1.7 million sizes is
   one pass, drawing touches only what is visible, and nothing is sorted before you look at it.

The snapshot lies in `C:\ProgramData\resttree` (about 85 bytes per file: 150 MB for the drive above) and only administrators can read it, because it holds
every file name.

## Limits

- NTFS drives with administrator rights get the fast path. Other file systems, network paths and runs without the rights use the folder walk.
- The first scan is bound by the drive. When the change journal has overflowed since the last scan, the next one is a first scan again (see Speed).
- Scans of a single folder, and of a drive without administrator rights, show too little allocated space for files that Windows itself keeps compressed
  (`C:\Windows` here: 7.4 instead of 14.1 GB). Scan the whole drive for the right numbers.
- A file that a program is writing at this moment can be slightly behind in a fast scan (seen: a 391 MB database that was 0.4 MB larger). `Ctrl+F5` reads everything.
- When a file has several hard links, its space counts once; which of the links gets it can differ from WizTree's choice.
- Not there: duplicate search, live updates while the window is open, printing.

## Build

Rust 1.95 or later. With the GNU toolchain (as in `rust-toolchain.toml`) `gcc` and `windres` from msys2 (`ucrt64\bin`) must be on `PATH`; with the MSVC toolchain
delete that file (the exe then gets no icon unless `windres` is there).

```
cargo build --release
cargo test
```

Tests that need administrator rights or a copy of a file table are ignored by default; each says what it needs. The most important one,
`journal_scan_equals_full_scan`, changes hundreds of files in many ways and demands that a journal scan and a full scan of drive C: agree on every entry.
