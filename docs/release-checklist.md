# Release checklist

Run these by hand on a release build before tagging (`v*` tags build the
packages, see `.github/workflows/release.yml`). Automated checks cover what
they can (`cargo test`, including the maximize-button hit test in
`ferrite_core::window_frame`).

## Window behavior (Windows)

Ferrite draws its own title bar, so check that Windows still treats it as a
normal window, at 100%, 150% and 200% display scale:

- [ ] Hovering the maximize button shows the Snap Layouts flyout (Windows 11),
      and picking a layout snaps the window.
- [ ] Clicking maximize maximizes and restores; the maximized window doesn't
      cover the taskbar.
- [ ] Win+Left / Right / Up / Down snap, maximize and restore.
- [ ] Dragging the title bar to a screen edge snaps; dragging a maximized
      window down restores it.
- [ ] Double-clicking the title bar maximizes and restores.
- [ ] Right-clicking empty title bar space opens the system menu
      (Restore, Move, Size, Minimize, Maximize, Close), with the right items
      greyed out when maximized.
- [ ] Alt+Space opens the same menu at the window's corner.
- [ ] Alt+F4 closes the window, also while the palette, a popup or the
      terminal has focus.
- [ ] Every edge and corner resizes the window.

## Drives (Windows)

- [ ] With a USB stick open in a pane and the terminal open there, "Safely
      Remove" in the taskbar succeeds; Ferrite's panes move to home.
- [ ] "Eject drive" from the palette, the sidebar button and `E` in the
      Drives popup ejects it; with a file open in another program, the toast
      says what refused.

## Packages

- [ ] Windows zip: `ferrite.exe` starts and a PDF shows its first page.
- [ ] Linux `.deb` installs, `ferrite` starts, PDFs preview.
- [ ] macOS `.dmg`: the app opens (right-click, Open) and PDFs preview.
