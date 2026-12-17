# gitt

Git tools for the terminal, built on one shared core. The suite is named `gitt`, and each tool is a command of its own:

- `gitlog`: an interactive git graph. Browse the history of every branch, open a commit to see its files, then the diff of a file.
- `gitchange`: the changes that are not committed yet. It opens straight on the list of changed files, then the diff of a file, then the whole file: the same views as `gitlog`, without the graph. During a merge, it shows what you resolved.
- `gitmerge`: the conflicted files of a merge, a rebase or a cherry-pick, one at a time, on three columns: ours on the left, theirs on the right, and in the middle the result, which you edit. A model can propose a resolution, in the block and in the other files it involves; you review every line before it counts.

## Install

You need [Rust](https://rustup.rs) 1.88 or newer and `git` on your `PATH`.

Straight from GitHub:

```sh
cargo install --git https://github.com/charleshetier/gitt-tui
```

Or from a local clone:

```sh
git clone https://github.com/charleshetier/gitt-tui
cd gitt-tui
cargo install --path .
```

Both install the `gitlog`, `gitchange` and `gitmerge` commands into `~/.cargo/bin`. Run the same command again to update.

## Use

```sh
gitlog            # in the current repository
gitlog path/to/repo
gitchange        # the uncommitted changes of the current repository
gitchange path/to/repo
gitmerge         # the conflicted files of the current repository
gitmerge path/to/repo
```

Press `?` inside any of the tools for the list of shortcuts, or run it with `--help`.

A key means the same thing in the three tools. `j` `k` `h` `l` double the arrows. `n` and `N` go to the next and previous thing to look at in the code: a change in a diff, a conflict in `gitmerge`, a match while a search is on. `Tab` and `Shift+Tab` go to the neighbour one level up without leaving the view: the next commit from a list of files, the next file from a diff. `/` searches, `z` wraps the long lines, `y` copies, and the next key says what, `R` reads again from git, `q` and `Esc` go back. `V` selects — lines of a diff to copy, commits of a branch in the graph — and `Ctrl+V` pastes into a search.

`gitchange` compares the working tree and the index to HEAD, and lists the untracked files too. `Enter` opens the diff of a file, `Enter` again the whole file; `R` reads the changes again. The selection with the mouse, the search with `/` and the wrapping with `z` work as in `gitlog`; what belongs to the graph (commit search, branch commands, `H`) is not there.

**What a merge resolved.** While a merge, a rebase or a cherry-pick waits on conflicts, "what differs from HEAD" is everything the other branch brings, and the question before concluding is another one: *what did I decide?* `gitchange` then opens on the answer — `Resolution of the merge: release` — and compares the working tree to what git merged on its own. A file git merged cleanly is not listed. A conflict you settled is, with what you made of it. And so is a file the merge never stopped on but that you changed to follow a conflict: code one side had moved there, a call site, a test. That last kind is the one a review of the conflicted files alone never shows.

```text
 Resolution of the merge: release
 what you resolved, compared to what git merged on its own · m: all changes since HEAD
 2 files changed                                                    +7  −16
 M nextjs/src/app/api/search/route.ts                               +0  −14
 M nextjs/src/lib/search/sort.ts                                    +7   −2
```

`m` goes to all changes since HEAD and back, and `R` notices a merge that started or ended meanwhile. The comparison rests on `AUTO_MERGE`, the tree git keeps of its own merge, conflict markers included: the `ort` strategy writes it, the default one since git 2.34. Without it — an older git, a `stash pop` — the list is the usual one, against HEAD. On the command line the same view is `git diff AUTO_MERGE`, and after the commit `git show --remerge-diff`.

A click selects, `Enter` opens. Clicking a commit in the graph, or a file in a list, moves the selection there and opens nothing: the next level is one `Enter` away, as it is from the keyboard. Only a detail that is already open follows the click — with the files of a commit on screen, clicking another commit shows its files — and from a diff, a click on a commit goes back to that detail.

`y` copies, and like `s` and `b` it opens a small menu: the next key says what. `yy` copies what the line stands for — the hash of a commit, the path of a file, the name of a branch in the hierarchy — as `yy` copies the line in an editor.

| | |
|---|---|
| `yy` | this line: the hash, the path, or the branch |
| `yc` `yh` | the commit hash, whole or short |
| `ym` `ys` | the whole message, or its subject line |
| `ya` `yd` | the author, with the address; the date |
| `yt` `yb` | a tag or a branch on the commit |
| `yf` `yn` `yp` | the path of the file in the repository, its name, its full path on the disk |

The menu only lists what there is to copy where you are: a commit has no file until one is selected, and `gitchange` has files and no commit. A commit with several tags, or several branches, opens a list instead of guessing: `j` `k` and `Enter` choose, and a digit takes the one of that rank at once. The whole message, the address of the author and the date are read from git at the moment they are asked for. Any other key closes the menu.

Two copy icons sit in the commit view for the mouse: the one beside `Commit abc1234` copies the hash, the one at the end of the subject line copies the whole message.

Drag the mouse over the code of a diff to select it: the text is copied to the clipboard when the button is released.

`V` does the same without the mouse. It takes the first line of code shown, `j` and `k` grow or shrink the selection, `y` copies it and `Esc` drops it — so scroll the first line you want to the top, then take as many as you need. With lines selected `y` copies them at once, as it does in visual mode; the menu is for when nothing is.

Press `H` in the graph to jump to the HEAD commit, without opening it.

### Collapsing a branch

A graph with many branches is long to read. Press `c` on a commit to collapse its branch: the commits that follow it on the same line are put away behind the first of them, which stays on screen. `c` on that commit expands it again, and `C` expands everything.

```text
▾ ●─┼─╮ Merge feature/parser
  ● │ │ Reader: buffer size
  │ ● │ Lint: config file
▾ │ │ ● ◀ feature/parser  Parser: recover from errors
  │ │ ● Parser: tests
  ● │ │ Docs: usage
  │ ● │ Lint: rules
  │ │ ● Parser: errors
  ●─╯ │ Fix the reader on empty files
  │   ● Parser: grammar
  │   ● Parser: tokens
▾ ●───╯ ◇ v0.1.0  Add the reader
```

and, after `c` anywhere on `feature/parser`:

```text
▾ ●─┼─╮ Merge feature/parser
  ● │ │ Reader: buffer size
  │ ● │ Lint: config file
▸ │ │ ⊕ ◀ feature/parser  +4  Parser: recover from errors
  ● │ ┆ Docs: usage
  │ ● ┆ Lint: rules
  ●─╯ ┆ Fix the reader on empty files
▾ ●───╯ ◇ v0.1.0  Add the reader
```

A fold shows in four places. Its commit wears `⊕` instead of `●`, a chip in the colour of the branch says how many commits it puts away (`+4`), a chevron stands in the margin, and where rows of other branches run alongside, the line of the folded branch turns dotted (`┆`): commits are hidden along it. The header adds them all up — `4 commits collapsed` — so a graph that does not show everything says so.

**A fold never lies about the graph.** A commit another branch hangs on stays in sight — a merge, a commit a branch starts from, the parent a merge points at — and so does a commit that carries a branch or a tag. So `c` collapses a *stretch*: from the nearest such commit at or above the cursor, down to the next one. A feature branch folds whole behind its tip; on `main`, the plain commits between two merges fold behind the upper one and the merges remain, which is what the trunk is read for. The rows of the parallel branches, which the date order weaves between those commits, do not move.

**A selection folds too.** `V` selects commits in the graph, along the branch of the cursor. `j` and `k` extend it by jumping to the next commit *of that branch*, over the rows of the branches that run beside it: those rows are not selected, and do not take the colour of the selection. `g` and `G` go to the ends of the branch. Then `c` collapses the selection — a commit that has to stay in sight cuts it in two, and the message says how many were held — `y` copies the hashes of the selected commits, one per line, and `Esc` drops the selection.

With the mouse: a dim chevron in the margin marks each commit a fold can start from. Click it to collapse; click the chevron or the chip of a fold to expand it.

The cursor only stops on what is shown. Folds last for the session: they are found again after `R` and after a change of the branches shown, and step aside during a search, which has no graph and lists every commit it finds. Going to a commit a fold hides — from the history of a file, or by leaving a search on it — expands that fold: you went there to see it.

| | |
|---|---|
| `c` | collapse the branch under the cursor, or the selection; on a fold, expand it |
| `C` | expand all |
| `V` | select commits along the branch: `j` `k` `g` `G` extend, `c` collapses, `y` copies the hashes, `Esc` drops |

### Branches stay in sight

Scroll down, and the label of a branch leaves by the top while its commits are still on screen. So each branch whose line comes down into the view keeps a row above the graph, pinned there:

```text
  ○             ◀ HEAD → main
  │ ○           ◀ feature/lint
  │ │ ○         ◀ feature/parser
  │ │ ● 8e23bc7 Parser: tests
  ● │ │ 847ea9e Docs: usage
  │ ● │ ff385bd Lint: rules
```

The section reads like the graph it sits on: a hollow bullet in the column of the branch — its commit is further up — the label where commits wear theirs, and the columns going on underneath. The label is that of the nearest commit above, on the same line, that carries a branch; a tag is not a branch and is not pinned. A line with no branch on it — one deleted after its merge — only passes through.

Click a pinned branch to go to its commit. The section comes and goes as you scroll, takes a third of the graph at most — the last row then counts the branches left out, `+2 more` — and `b` `p` turns it off and on.

### The history of a file

Press `L` on a file — selected in a list, or open as a diff or whole — to read its history without leaving where you are: a panel opens over the view, with the commits that touched the file on one side and, for the one selected, its whole message and what it changed in that file on the other. Renames are followed. `Esc` closes it, and the view underneath has not moved.

On a diff the panel opens narrower than the file: on **the lines of the change on screen** — the first one shown, the one `n` just brought you to. Git follows those lines from commit to commit (`git log -L`), so in a file of two thousand lines you read the two or three commits that wrote this block, and of each only what it did to it. `Tab` widens to the whole file and narrows back.

| | |
|---|---|
| `j` `k` `g` `G` | choose a commit |
| `PgUp` `PgDn` `Space` | scroll what it changed; the wheel does too |
| `Tab` | the block ↔ the whole file |
| `Enter` | in `gitlog`, go to that commit in the graph, with the file open; elsewhere, give the whole panel to the detail |
| `y` | the copy menu, on this commit: `yy` `yc` hash, `yh` short, `ym` message, `ys` subject, `ya` author, `yd` date |
| `Esc` `q` `L` | close |

A commit is read from where it stands: the history stops at the commit you are looking at. What is not committed yet starts from HEAD, and the lines followed are the ones the change replaces. The hundred most recent commits are read, in the background — following lines through a long history can take a second or two.

### Opening the file in Neovim

Run from a terminal of Neovim — `Snacks.terminal("gitchange")` under LazyVim, or `:terminal` — `gitlog` and `gitchange` can hand the file you are looking at to the Neovim around them.

| | |
|---|---|
| `e` | open the file in the window you came from; the tool hides, and keeps running |
| `E` | open the file in a new tab; the tool stays where it is |

From a diff or from the whole file, the cursor lands on the change on screen — the one `n` just brought you to. From a list of files no line is aimed at, and Neovim opens the file as it usually does. The file is the one of the working tree: from a commit of `gitlog` you get what the file has become, at the line it had then, and a file that is no longer there says so instead of opening empty.

After `e` the tool is hidden, not closed: the key that opened it brings it back, on the same file and at the same place. Under LazyVim that key is a toggle of Snacks, which finds a terminal again by its command and its folder:

```lua
{ "<leader>gc", function() Snacks.terminal("gitchange", { cwd = LazyVim.root.git() }) end, desc = "gitchange" },
```

What came back does not read git again by itself: `R` does, once you have edited the file.

Nothing is installed in Neovim. It gives the address of its server to the programs of its terminals, in `$NVIM`, and the tool asks through it: `nvim --server "$NVIM" --remote-expr …`, so `nvim` has to be on the `PATH`. A terminal of Snacks is hidden by Snacks; any other floating terminal is hidden as a window; a terminal in a split stays in sight, and the file opens in the window beside it. Outside Neovim the two keys say so and do nothing. `gitmerge` does not have them: there `e` goes to the end of a word, in the result you edit.

Press `z` to wrap the long lines instead of cutting them, in the graph and in the code of a diff; press it again to cut them. In the graph, the branches and tags of a commit also wrap onto the next rows rather than ending in a `+N`, so a commit that carries many of them shows them all.

Press `b` for the branch commands: `b` `f` opens the list of branches, to pick with `Space` the ones the graph shows (`v` checks all or none, `/` searches the list, `Enter` applies); `b` `o` shows or hides the remote branches, `b` `O` shows the remote branches only; `b` `t` shows or hides the tags; `b` `p` pins the branches above the graph, or not; `b` `h` opens the branch hierarchy.

In the hierarchy, `y` copies the name of the branch under the cursor and `r` makes it the root of the tree, for the rest of the session — useful when the trunk of the repository is not one of `main`, `master`, `trunk` or `develop`, which is what the view takes as its root otherwise. Two branches on the same commit are shown side by side rather than one under the other, and among the branches of one level those that carry none come first.

Press `/` on a diff to search its code. The matches follow the typing; `Enter` keeps the search, then `n` and `N` go to the next and previous match, and `Esc` clears it. The case is ignored unless the search has a capital letter.

## gitmerge

Run `gitmerge` when a merge, a rebase or a cherry-pick stops on conflicts. It shows one conflicted file at a time; `Tab` and `Shift+Tab` go to the next and previous one.

The header and the two side columns say which branch each side comes from. A side that is the tip of a branch wears its name: `merge: feature → main`. A side that is a commit further down wears the commit, then the branch that holds it: `theirs · d84e5f5 (feature)` for a cherry-pick, or for a rebase that stopped on a commit in the middle of the branch it replays. During a rebase HEAD is detached, so ours is a commit too: `9b8619e (main)` while nothing is replayed yet, then `a1b2c3d (onto main)` — the commits already replayed sit on `main` and belong to no branch. When two branches stop on the same commit, the one you named to git wins. `gitchange` names what arrives the same way in the title of a resolution.

The three columns are aligned block by block. A change made by one side only is already in the result, as git would take it; a conflict waits, with the common ancestor in the result, until you settle it:

- `>` takes ours, `<` takes theirs. In a conflict, taking the other side afterwards adds its lines below the first; taking a side twice keeps that side alone. The same keys work on any changed block, to put a change back or leave it out. The arrows `»` and `«` beside a block do the same with a click.
- `m` merges a conflict word to word, when the two sides changed different words of the same lines: such a conflict is shown in ocre rather than red, and the status bar calls it a simple conflict. `M` does the same for every simple conflict of the file, in one step that `u` undoes as a whole. The criterion is the one of IntelliJ's magic wand: git merges whole lines, this merges the words inside a line, and gives up on the conflict as a whole as soon as the two sides touched the same word. Two different words of the same line do merge, even when the result makes no sense — read it before you save.
- `Space` keeps the result as it is, and the conflict is settled.
- `n` and `N` jump to the next and previous conflict, `}` and `{` to the next and previous change, conflict or not.

Inside a conflict, the colour comes in three shades: the whole block wears the first, so you see where it begins and ends; a line a side actually changed wears the second; and within such a line, the words that differ wear the third. A conflict can span thirty lines while each side only touched two of them, and this is how you see which. The middle column keeps the shade of the block until you settle the conflict, since the result holds the common ancestor and has changed nothing of its own.

The result is edited as in vi, with the cursor of the terminal: a block over the character in normal mode, a bar between two characters while you type, where the next one will land. The keys are commands in normal mode; `i`, `a`, `I`, `A`, `o`, `O` or `Enter` switch to insert mode, where they are typed, and `Esc` comes back. `h` `l`, `w` `b` `e`, `0` `$` `^` move in the line, `x` deletes a character, `dd` a line, `u` undoes and `Ctrl+R` redoes, block choices included.

Copying and pasting follow vi as well, and the register is shared with the system clipboard: what you copy here pastes elsewhere, and what you copied elsewhere pastes here. `yy` copies the line, `y>` and `y<` copy what ours or theirs holds for the block under the cursor — the keys that take a side, after the one that copies — and `yf` `yn` `yp` the path of the file, its name, its full path, as in `gitlog`; a small menu recalls them while `y` waits. `p` and `P` paste after or before, `v` and `V` select by characters or by whole lines — the motion keys extend the selection, `y` copies it, `d` or `x` cuts it, `Esc` drops it. A paste knows what it holds: lines land between two lines, a piece of a line lands inside one. `dd` and `x` fill the register too, as they do in vi. `Ctrl+V` pastes wherever you are, insert mode and the search bar included.

A selection also names blocks. With one in place, `>`, `<`, `Space` and `m` act on every block it crosses instead of the one under the cursor — *take ours in these four* is three keys, and one step to undo.

Without a system clipboard — a remote session, a terminal with no display server — the register still works between the three tools of one window, and the status bar says so rather than failing quietly.

`Ctrl+S` writes the result to the file and nothing more. `S` writes it and stages the file (`git add`), which tells git its conflict is resolved, then opens the next file that still waits; it refuses while a conflict of the file is not settled. When every file is staged, the tool says how to conclude: `git commit` for a merge, `git rebase --continue` for a rebase. Quitting asks first when a result is not written.

`/` searches the result, `z` wraps the long lines and `R` reads the conflicts again from git, as in the other tools.

**A file beside the conflicts.** A conflict is not always resolved where it stands. When one side moved the code the other side changed, the block keeps the call and the change belongs in the file the code went to — a file the merge does not stop on. `f` opens any file of the repository beside the conflicted ones: type a few letters of its path, in any order, the list follows, the arrows or `Tab` choose and `Enter` opens.

```text
─ ours · develop ───────────────────┬─ file · nextjs/src/lib/search/sort.ts ────── not saved ─
  4   }                             │  4   }
  5   if (index === "data") {      »│  5   if (index === "data" || !index) {
  6     return { sort: [name] };    │  6     return { sort: [sortRank, name] };
  7   }                             │  7   }
```

It shows on two columns: ours — HEAD — on the left, and the file as it is on the disk, which you edit exactly as you edit a result. There is no right column: what the merge brought into the file is already there, and shows as a change against ours. An edit faces the lines it replaces; `>` puts ours back, `<` the file of the disk, `u` undoes, `Ctrl+S` writes and `S` writes and stages. `Tab` and `Shift+Tab` walk the conflicts and the files beside them alike.

So the hand-made version of *the code moved* stays in one tool: `y<` on the conflict copies what theirs wrote, `f` goes to the file, `p` pastes it there. A file you opened and left alone waits for nothing. One you edited is the next stop of `S`, and holds the *all is resolved* until it is staged: the merge commit would leave without it otherwise. When everything is settled, [`gitchange`](#use) shows what you decided, across all the files, before `git commit` concludes.

**What each side did.** `L` opens [the history](#the-history-of-a-file) of what the cursor is on, cut in two: **Ours** and **Theirs**, each with the commits of its branch since the common ancestor. On a conflict or a changed block, these are the commits that touched *those lines* — usually one or two a side, which is the whole question of a conflict: who changed this, and why. Read the messages, look at what each commit did to the block, then decide. `Tab` widens to everything each side did to the file. A side that has no line in the block — it removed them, or never had them — falls back to the history of the file, and says so. Outside a change, the panel shows the file. Reading it changes nothing, and stays open to you while the model works or a proposal waits.

### Asking a model

`Alt+M` asks a model to resolve the conflict under the cursor — the `m` of the word-to-word merge, with a brain behind it. It answers with lines, and with the reasons for them; nothing is decided until you say so.

The model does not merely read the block. It is given the three versions, the lines around them, and the commits of each side on that file — then it reads the repository itself, with five read-only tools: `git_log` and `git_show` for the intent behind a change, `git_diff` for a whole side, `read_file` for the code as it stands, and `grep` for where something went. That last one is the point of the exercise: when a side moved or renamed the code the other side changed, the resolution is not in the block, and a model that cannot look around will quietly drop one side's work. It has no tool that writes.

While it works, the block belongs to it: its result turns violet, a spinner runs in both gutters, the whole block fades a shade, and the result stops taking edits — a proposal is written for the block the model read, so that block must not move under it. Reading, searching, copying and changing file all stay open. The status bar says what it is doing — thinking, answering, reading a file — and for how long; `Alt+R` opens its journal, and `Esc` gives it up, stops the call and hands the block back. The answer arrives in the result in violet — a shade that is neither taken, dropped nor edited, so a proposal is never mistaken for a decision:

- `Enter` keeps it. It becomes an edit like any other, and `u` undoes it.
- `Esc` refuses it: the result goes back to what it was, and `u` brings the proposal back if you change your mind.
- `e` shows why: what each side wanted, what the model could not check itself — a call site elsewhere — the changes it asks in other files, and what it read to say so. The status bar says when there is something to check, so it is not found out after the fact.
- `Tab` cycles through its other ideas, when the choice depends on something only you know. Each one lands in the result in turn, so you compare the code, not the description.
- `Alt+M` again, on a proposal, refuses it and asks afresh.
- `Alt+N` adds a note before asking: *keep their rewrite*, *this helper moved to util.rs*, *answer in French*.

**A change elsewhere.** When the model finds that the code one side changed now lives in another file, the lines of the block are only half of the resolution, and a note saying *remember to change sort.ts* is the half that gets lost. So a proposal can carry the other half: for each place, the file, the lines to replace and the lines that replace them. It is still a proposal — the model has no tool that writes — and it is checked before it reaches you: the file must exist and not be in conflict itself, and the lines to replace must be in it once and only once. A change that does not hold goes back to the model, with the reason. If its second try does not hold either, the block is proposed without it, and what failed is told under *To check* rather than applied half-way.

The status bar announces it — `proposal (high) · +1 elsewhere` — and `e` lists each one with its size and its reason. Above the code, the title of the result says where the arrows lead:

```text
─ result · …/app/api/search/route.ts ─ → change in sort.ts ─ not saved ─
```

`→` goes there and `←` comes back, without deciding anything: looking is not keeping. With more to judge the title names both sides, `← block 1 · change in sort.ts →`; on a narrow screen it leaves its room to the path of the file, and the status bar alone recalls `← →`. Outside a review the arrows move the cursor, as they always did, and `h` `l` keep doing so during one.

Then they are judged like the blocks, one at a time and each in its own file:

- `Enter` on the block keeps its lines and takes you to what it asks elsewhere: the other file opens [beside the conflicts](#gitmerge), the proposed lines in violet in the middle, the lines they replace on the left. It is a diff, in the columns you already read.
- `Enter` keeps that change, `Esc` refuses it and the file is what it was; `←` `→`, or `n` and `N`, look at the others first, `Alt+Enter` keeps everything left.
- Refusing the block refuses what it asked elsewhere: the change has no reason left. A file opened for the review, and where nothing was kept, closes with it.
- `Tab` still cycles the other ideas of the block; the changes elsewhere go with the proposal as a whole, and each is yours to refuse.
- Keeping the block and refusing its change elsewhere is allowed — you may want to write it yourself — but the result may not hold without it. The message says which file was left alone, and `S` asks once before it stages.

Nothing is written during the review. A change you kept is an edit in a file open beside the conflicts: not saved yet, `u` undoes it there, and it is the next stop of `S`. Several changes in one file keep their places whatever you decide of each. If the file moved under the model — you edited it meanwhile — the change that no longer fits is not applied: it joins *To check* in `e`, with what it was meant to do.

**Several conflicts in one request.** Two conflicts of a file usually have one cause — a rename, a changed signature — and a model that sees them together resolves them better, and for less, than two requests that each rediscover it. So `Alt+M` asks about every pending conflict a `v` or `V` selection crosses, and `Alt+Shift+M` about all those of the file, as `M` follows `m`; `Alt+Shift+N` is the note for the whole file. They go out numbered, in a single conversation: the model looks once, then proposes block by block. One request carries eight blocks at most; past that the wait grows and the answers lose their edge, and the tool says so instead of sending.

The proposals come back together and are judged one at a time, each followed by what it asks elsewhere. The status bar says which one you are on — `block 2/3` — and the cursor goes to it; `Enter` keeps it and moves to the next, `Esc` hands that one block back to its conflict without touching the others, `n` and `N` look at another before deciding, and `Alt+Enter` keeps all that are left. If the model stopped halfway, what it did propose is still yours to judge, and the tool says how many are missing. `u` undoes the whole review in one step.

**Reading its mind.** A model that thinks for two minutes and a model that is stuck look the same from a spinner. `Alt+R` opens the journal of the request: what the model tells itself as it comes, what it answers, each tool it calls and what came back, each proposal — and the ones sent back to it — and, after every round, the tokens in and out and why the round ended. The panel follows the end while the model works; `j` `k`, the arrows, `PgUp` `PgDn` and `g` scroll back, `G` follows the end again, `Esc` or `Alt+R` closes it. The request goes on underneath, and `Esc` once more gives it up.

The journal outlives the request, which is when it is needed most: `Alt+R` shows the last one until the next is asked, with how it ended. A request that fails says so in the message line and points there. The case worth knowing is the token limit: a thinking model can spend its whole answer reasoning and never reach the tool call, and the journal then ends with *the answer was cut at the token limit after 32768 tokens, all of them spent thinking* — raise `limit.output`, or make it think less (a lighter `chat_template_kwargs`, a lower reasoning budget). A model that refuses, a provider that returns an error, a server that goes silent: each ends the journal in its own words.

While proposals are open nothing else writes to the result, in the conflicted file or beside it: each idea you try is laid over the result as it was before, and an edit made in between would be lost without a word. Decide, then edit.

The conversation stops as soon as the model proposes, and after eight rounds of reading without an answer it is given up — two more for each further block, twenty at most. No clock cuts a round short: a model may think as long as it keeps sending something, and only a server silent for five minutes, or one that does not answer the connection within twenty seconds, is given up on. While it works the tool stays readable: move, search, copy, change file.

What leaves your machine: the block in its three versions, the lines around it, the commit subjects of that file, and whatever the model then asks to read. A local server (LM Studio, Ollama) keeps all of it on the machine; a hosted provider does not. There is no model configured until you write one in `providers.json`, and `Alt+M` says so rather than guessing one.

A terminal sends `Alt+M` as an escape sequence, which every terminal of Linux and Windows does; on macOS, Terminal.app needs *Use Option as Meta key*, or another key in `keys.json` — `"gitmerge": { "propose": "!", "propose-all": "alt+!" }` works without rebuilding anything.

The call goes through `curl`, which every system has and which honours `HTTPS_PROXY` and the certificate authorities of the system — what a company proxy needs. The suite gained no HTTP dependency for this. The answer is asked as a stream, which is what feeds the journal as the model thinks; a server that ignores the request and answers in one piece is read all the same, and `"stream": false` in the options of the model turns the stream off where a gateway cannot carry it — the journal then fills round by round instead of word by word.

What it does not do yet: a change elsewhere replaces lines of a file that exists — the model cannot propose a new file, nor a change in a file that is itself in conflict, and says so in its notes instead; a file deleted on one side, a binary file and a file that is not UTF-8 are listed but have to be settled with git; the result always starts from the versions git keeps in its index, so hand edits already made in the conflicted file are not picked up (a message says so); and there is no selection with the mouse in this tool.

## Display

The icons expect a [Nerd Font](https://www.nerdfonts.com). Without one, use `--plain` or set `GITLOG_PLAIN=1`.

Code is syntax highlighted on terminals with 24-bit colours: always on Windows, elsewhere when `COLORTERM` is `truecolor` or `24bit`. Use `--no-syntax` to turn it off.

The branch hierarchy view (`b` `h`) needs git 2.41 or newer.

## Configuration

Everything below is optional: without a single file, the tools behave exactly as above. They read their configuration from one folder, shared by the three of them:

| | |
|---|---|
| Linux, macOS | `$XDG_CONFIG_HOME/gitt/`, or `~/.config/gitt/` |
| Windows | `%APPDATA%\gitt\` |
| anywhere | the folder named by `GITT_CONFIG`, which wins over both |

The files are JSON, and accept `//` and `/* */` comments, as `opencode` and VS Code do. A file that cannot be read is reported in the message line when the tool opens, and the others are read all the same.

### keys.json — the shortcuts

A section per tool, plus `all` for the three of them at once; a tool's own section wins over `all`.

```jsonc
{
  // z wraps the long lines by default: w did, once
  "all":      { "wrap": "w" },
  "gitlog":   { "head": "ctrl+g", "copy": "c" },
  "gitmerge": { "keep": "k", "merge": "ctrl+m" }
}
```

A key is a single character (`w`, `?`, `G` — the case is the one you write), or a name: `space`, `esc`, `enter`, `tab`, `backtab`, `backspace`, `delete`, `home`, `end`, `pgup`, `pgdn`, `up`, `down`, `left`, `right`, `f1` to `f12`. Prefix it with `ctrl+` or `alt+` to hold a modifier.

The action names are those of `gitlog` and `gitchange`:

`quit` `up` `down` `top` `bottom` `left` `right` `head` `wrap` `branches` `search` `find` `nodes` `refresh` `resolution` `root` `copy` `select-lines` `collapse` `expand-all` `history` `edit` `edit-tab` `next` `previous` `help`

and those of `gitmerge`, the keys of its editor included:

`quit` `up` `down` `top` `bottom` `next-conflict` `previous-conflict` `next-change` `previous-change` `take-ours` `take-theirs` `keep` `merge` `merge-all` `stage` `refresh` `wrap` `copy-line` `paste` `paste-before` `select` `select-lines` `find` `help` `left` `right` `line-start` `line-end` `first-word` `word-next` `word-previous` `word-end` `insert` `append` `insert-line-start` `append-line-end` `open-below` `open-above` `delete-char` `delete-line` `undo` `propose` `propose-all` `propose-with-a-note` `propose-all-with-a-note` `reasoning` `history` `open-file`

`copy` is the key that opens the copy menu; pressed twice it still copies the line, wherever you put it. The keys inside a menu — those of `s`, `b` and `y` — and inside the history panel do not move.

An action you move leaves its own key free, and that key then does nothing; two actions swapping their keys both work. The arrows, `Enter`, `Esc`, `Tab`, the digits of the levels and `Ctrl+S` stay where they are, and in the insert mode of `gitmerge` nothing is moved: the keys are typed. Beware of the control keys a terminal cannot tell apart: `ctrl+h` is `backspace`, `ctrl+i` is `tab`, `ctrl+m` is `enter`, and `ctrl+[` is `esc`. The help panel and the message line keep the original keys.

### theme.json — the colours of the code

A colour per scope selector, in the names of the Sublime Text grammars that syntect uses. Your rules are read before the built-in Dark+ ones and win over them at equal precision, so `comment` is enough to recolour every comment; a rule of the theme that is more precise still holds where it applies. A selector written exactly as one of the built-in rules replaces it.

```jsonc
{
  "comment": "#7f9f7f",
  "keyword, storage": "#569cd6",
  "entity.name.function": "#dcdcaa"
}
```

Code that no rule tints keeps the text colour of your terminal, so that it matches the rest of the interface; change it in your terminal, not here.

### providers.json — the AI models

Read, and nothing uses it yet: the file is there so a tool of the suite can find your models the day one needs them. The format is the one of [opencode](https://opencode.ai), so its own `opencode.json` can be copied here as it is.

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "lmstudio": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "LM Studio",
      "options": { "baseURL": "http://127.0.0.1:1222/v1" },
      "models": { "deepseek-r1-0528-qwen3-8b": { "name": "DeepSeek R1" } }
    },
    "anthropic": {
      "options": { "apiKey": "{env:ANTHROPIC_API_KEY}" }
    }
  },
  "model": "lmstudio/deepseek-r1-0528-qwen3-8b"
}
```

**Keys stay out of the file.** `options.apiKey` holds where the key is, not the key:

| written | where the key is read |
| --- | --- |
| `{env:ANTHROPIC_API_KEY}` | the environment variable, at the moment the key is needed |
| `{file:~/.keys/anthropic}` | that file's content, trimmed — `~` is your home folder |
| *absent* | `<PROVIDER>_API_KEY`, the variable the clients expect by convention — `anthropic` gives `ANTHROPIC_API_KEY` |
| anything else | the key itself, in clear in the file |

A variable that is unset, or set to nothing, is reported as missing rather than taken for an empty key, and the key is never printed: a trace shows where it comes from, never what it is. `options.baseURL` accepts `{env:…}` too, resolved when the file is read; if the variable is missing the address is kept as written and the line is reported at startup.

The file is read as opencode writes it: comments and trailing commas are allowed, and the fields gitt does not use are stepped over rather than refused — the same file can serve both.

`model` names the one `gitmerge` asks with (see [Asking a model](#asking-a-model)). The two providers the suite knows need no address: `anthropic` and `openai` have theirs, and speak their own dialect; anything else speaks the dialect of OpenAI and gives its `options.baseURL`. Whatever answers must be able to call tools: that is how a proposal comes back.

| read | what it does |
| --- | --- |
| `model` | `provider/model`, the one asked |
| `provider.<id>.options.baseURL` | where to call; `{env:…}` resolved when the file is read |
| `provider.<id>.options.apiKey` | where the key is (see above); never read until a call is made |
| `provider.<id>.options.headers` | headers a company portal wants besides the key; `{env:…}` too |
| `provider.<id>.npm` | only to tell the dialect of Anthropic from the other |
| `models.<id>.options` | sent with every request, and it wins over gitt's own defaults |
| `models.<id>.limit.output` | tokens granted to the answer, reasoning included; 8192 without it |
| `models.<id>.interleaved.field` | where the model reads its own reasoning back, from one round to the next |
| `instructions` | files appended to what the model is told |

`models.<id>.options` is what makes a server behave: a vLLM that starts in non-thinking mode only reasons if `chat_template_kwargs.enable_thinking` is sent, and `temperature` there replaces the 0 gitt would otherwise ask for. It is also where `"stream": false` goes.

A request spans several rounds, and a model served with `preserve_thinking` expects to find what it thought in the earlier ones. `interleaved.field` names the field of its messages where gitt puts it back — `reasoning` for a vLLM, `reasoning_content` for others. Without it the reasoning is shown in the journal and not sent again.

```jsonc
"models": {
  "qwen36-35b-a3b-fp8": {
    "name": "Qwen3.6-35b-a3b-fp8",
    "options": {
      "temperature": 0.6,
      "chat_template_kwargs": { "enable_thinking": true, "preserve_thinking": true },
    },
    "interleaved": { "field": "reasoning" },
    "limit": { "output": 32768 },
  },
},
```

Ignored, with no complaint: `variants` (gitt asks once, the same way), `reasoning` and `tool_call` (it asks for tools in any case, and shows whatever reasoning comes), `limit.context`, and `models.<id>.id`, whose key already says it.

`instructions` adds files whose content is appended to what the model is told — the habits of the house, or the language you want the reasons in:

```jsonc
{ "instructions": ["gitt.md", "~/notes/merge-style.md"] }
```

A relative path is read from the configuration folder.
