# Arsenal: Design

Updated December 23, 2026 · Priglmeier

**Arsenal: ARma Server ENvironment App Launcher**

The general rules come from TerraGraphica's design.md (0.11.670, §2, §8.4, and §10). Only the rules that fit a server launcher are here. The rules for maps, palettes, tools, and picture exports are left out.

## 1. Purpose

Arsenal is a desktop launcher for an Arma Reforger dedicated server on Windows and Linux. It edits the server's JSON config, manages mods, builds the launch parameters, starts and stops the server, and shows its logs and its CPU and RAM use. The Pesticide tab shares bans between servers.

## 2. Principles

- **Change only what is asked.** One step at a time. Working features are not reworked on the side.
- **Ask first.** When something new raises a question, it is asked before the work starts.
- **US English** in all text (color, center, gray).
- **Never the word "make"** in app text. Use "create" or a plainer verb.
- **Function over decoration.** No extra buttons, icons, or panels.
- **One setting in one place.** The same value is never set in two places.
- **One program.** Everything is in `arsenal`. A second program or a system service is agreed on first.
- **Independent of Pesticide.** Arsenal works without the mod, and the mod works without Arsenal.
- **Nothing is lost.** Unknown values in a config file are kept when it is saved.
- **No copied code** from other projects. Open-source libraries are fine.

## 3. Layout

- **Menu bar:** File, Server, View, Help.
- **Toolbar:** Start Server, Stop, Restart, the server's state, and the config file.
- **Panels:** Each panel is a tab the user can move, split, or close. View › Reset Layout puts them back.
- **Status bar:** The last message at the left, and the problem count at the right.
- A panel's sections go in the order they are used.
- A panel that is too tall is split into sub-tabs.

## 4. UI Standards

### Text

- Labels, buttons, tabs, and titles use Title Case. Messages and tooltips are sentences.
- A section name is body text in bold, never larger and never small.
- Small text is only for help and notes. It is 1 point under the body size.
- A note says what a section is, in one short line of about 35 characters at most. How to use it belongs in the Help. New notes are agreed on first.
- Text never widens a window. It wraps onto more lines.

### Spacing

- The steps are 4, 8, 12, 16, and 24 points.
- Rows, lines of text, and buttons are 8 points apart.
- Rows that belong together form a group. Groups are 12 points apart.
- Dialogs have 24 points of padding.

### Controls

- Labels line up in one column, and their controls line up in the next.
- A button with words is full size. Only a button with a single symbol is small.
- Pull-downs are 150 points wide, or 110 in a list's row.
- A button that cannot be used now is grayed out, and its tooltip says why.
- Lists use the height there is before they scroll.

### Windows

- Every dialog is centered and opens at the full size of its contents, with no scroll bar when the screen has room.
- A window keeps one size when its tabs change.
- Dialog buttons are at the left, with the main action first and Cancel last.
- Esc does the same as Cancel.
- An action that is hard to undo asks for a second click, such as Promote To Master.
- Unsaved changes ask first: Save, Discard Changes, Cancel.

### Menus and Tooltips

- Shortcut keys are at the right of a menu item. Only Windows and Linux keys are shown.
- A tooltip says what the control does, in one short sentence.

### Colors

- View › Settings has the Theme and the Highlight color. A new app-wide setting goes there.
- Themes are Dark (the default) and System.
- The highlight color shows what is selected: Blue (0, 92, 128, the default), Yellow (232, 182, 71), Orange (242, 130, 24), Red (220, 40, 40), or Custom. These are the Graphica apps' colors.
- Text on the highlight color is black or white, whichever is easier to read. Gray text is never on it.
- Green is good, yellow is a warning, and red is an error or a critical level.
- Colors come from `src/theme.rs`, never from a single panel.

## 5. Sharing

- The sharing runs inside Arsenal. Once it was set up it always starts with Arsenal, and it stops when Arsenal closes. Stop lasts until then. Changes from that time are sent later.
- Sharing does not need a running game server. Changes are sent as they happen. Sync Now compares everything with every connected server and says who is missing.
- The sharing log has every connection, each change sent and received, and every error. Log › Pesticide shows it.
- The Pesticide files follow Pesticide's `Sharing_File_Format.md`. The Pesticide project owns that format.
- All traffic between servers is encrypted. Private keys never leave their computer.
- Join codes and keys are never written to a log.
- Every value that is typed has a visible way to use it: Join for a code, and Apply Changes for changed settings. A refusal is shown next to its button.
- The master backs up the shared changes once a day and before each restore, and keeps 30 backups. They have no keys and no codes.
- Restore only adds what is missing. The newest change of each player still wins, so a removed ban stays removed.
- The master's clock counts. Differences to it are corrected and written to the sharing log.
- There is only one master. The highest promotion number wins.

## 6. Command Line

- Every command and option has a short and a long form, the same as in the Graphica apps.
- Exit codes: 0 done, 1 error, 2 bad usage.

## 7. Development

- The version changes only when Priglmeier asks. `BUILD_EPOCH` in `src/build_info.rs` changes with every change.
- Commits are by Priglmeier, over SSH, with no credit lines for tools.
- The Help is on the GitHub wiki.
- Tests never open a window on the user's screens.
- Something is called tested only when it was tested, and on which system.

## 8. Where Arsenal Differs Today

These are existing differences. None of them is changed without asking.

| Rule | Today |
|---|---|
| Rows are 8 points apart | 6 points (`src/theme.rs`) |
| Esc is the same as Cancel | Only Settings has it |
| Buttons with words are full size | Small: Remove in the lists, and Copy Path, set value, and clear in Launch Options |
| Title Case for buttons | "set value" and "clear" in Launch Options |
| Pull-downs are 150 points wide | They use the default width |
| Notes are short | Several notes in Launch Options are longer |
| Every command has a short and a long form | Only Help has both |
