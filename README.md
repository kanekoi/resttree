<p align="center"><img src="res/icon.png" width="160" alt="resttree icon: a tree whose crown is a treemap"></p>

# resttree

Shows what fills your disk, at once. A native Windows program in Rust: folder tree, file types, treemap, file search and CSV export
in one exe of about @EXE@ without a runtime or an installer. It works like WizTree, only much faster.

![resttree](res/screenshot.png)

## Speed

@SPEED@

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
   those clusters are read: 32 requests in flight, straight from the disk, and parsed by all processors while the next ones arrive.
2. **Every later scan.** The result is kept in a snapshot. NTFS's change journal says which files changed since; only their records are read again. Files that
   stay open while they grow are noted in the journal only once, so they are remembered and read every time.
3. **One flat array.** The tree is numbered breadth first: a folder's children are one block of memory and parents come first. Adding up 1.7 million sizes is
   one pass, drawing touches only what is visible, and nothing is sorted before you look at it.

The snapshot lies in `C:\ProgramData\resttree` (about 80 bytes per file) and only administrators can read it, because it holds every file name.

## Limits

- NTFS drives with administrator rights get the fast path. Other file systems, network paths and runs without the rights use the folder walk.
- The first scan is bound by the drive. When the change journal has overflowed since the last scan, the next one is a first scan again.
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
