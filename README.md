# Chromee

Chromee is a small Rust browser-shell prototype. Its window, tab management, and
toolbar are implemented in Rust; web pages are rendered by the operating
system's WebView engine (WebKit on macOS/Linux and WebView2 on Windows). This is
not a reimplementation of Chrome or the Chromium rendering engine.

## Features

- Multiple tabs with create, close, and switch actions
- Address bar with URL navigation and web search
- Back, forward, and reload controls
- `Ctrl+T`, `Ctrl+W`, and `Ctrl+L` shortcuts (`Command` on macOS)
- Automatically saves open tabs and restores them on the next launch
- A persistent bookmarks bar for saving and reopening pages
- Saves the 20 most recent downloads in a compact, right-aligned popup, previews
  downloaded GIFs, and lets you open a completed file or the downloads folder
- Dragging a file onto the toolbar shows a drop target and opens it in a new
  tab; pages retain the WebView's native file-drop behavior for uploads such as
  Facebook posts
- A built-in utilities menu with quick Facebook access and optional automatic
  Vietnamese Telex conversion for `aw`, `ow`, `uw`, and `uow` sequences
- A full-screen animated startup scene that smoothly reveals the restored page
- Checks the latest GitHub release in the background at startup and offers a
  button to open the download page when an update is available
- Six anime-inspired animated browser themes: original, sakura, starlight,
  aurora, sunset, and neon; the selected theme is saved with the session
- Memory saver: keeps up to two tabs rendered; older inactive tabs reopen at
  their latest URL when selected. Unsaved page state and back/forward history
  in discarded tabs are not retained.

The saved session stores tab titles and URLs in the operating system's local
application data directory. Download history is saved separately in local
application data; Windows downloads are stored in `D:\Chromee\file`, while
other platforms use the operating system's Downloads directory. The browser
does not save form contents, page memory, or per-tab navigation history.

## Run

Install Rust, then run:

```sh
cargo run --release
```

Linux builds need GTK 3 and WebKitGTK 4.1 development libraries. On Debian or
Ubuntu, install them with `sudo apt install libwebkit2gtk-4.1-dev`. Linux
currently requires an X11 session for child webviews. Windows requires the
Microsoft Edge WebView2 runtime.

## Windows installer

The `Windows installer` GitHub Actions workflow builds the 64-bit release and
packages `Chromee-Setup.exe`. Run it from the Actions tab with **Run workflow**,
then download the `chromee-windows-installer` artifact. The installer expects
the Microsoft Edge WebView2 Runtime to be present; Windows 11 normally includes
it. The app and installer use the Chromee logo icon. Update checks require an
internet connection and query the latest release on GitHub without blocking the
browser window. The Windows release starts
without showing a console window; debug builds keep the console for diagnostics.

This prototype has not been benchmarked against Chrome; page rendering and
startup performance depend on the platform WebView. It does not support
installing Chrome extensions or managing browser profiles.
