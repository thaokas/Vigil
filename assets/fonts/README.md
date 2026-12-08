# VIGIL Fonts Notes (Spike S2)

- **Target production monospace digit font** (`ADR-007`): `JetBrainsMono-Subset.ttf` (SIL OFL 1.1, subset covering `0-9 . : % / -` and basic ASCII labels, ~20–40 KB).
- **Spike S2 test fallback**: When `assets/fonts/JetBrainsMono-Subset.ttf` is not yet placed in this directory, `examples/spike_render_egui.rs` automatically falls back to system fonts installed on the target machine in order:
  1. `C:\Windows\Fonts\CascadiaMono.ttf` (matches `design/mockup.html` primary `--font-mono`)
  2. `C:\Windows\Fonts\consolab.ttf` / `consola.ttf`
- **CJK UI font**: Loaded from system `C:\Windows\Fonts\msyh.ttc` (face index `1` = `Microsoft YaHei UI`, fallback index `0` = `Microsoft YaHei`, fallback `msyhl.ttc`).
