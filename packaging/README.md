# Package manager manifests (prepared, not submitted)

These templates are **not** submitted anywhere. Publishing to Homebrew, Scoop or
Winget needs the repository owner's explicit approval, and each one needs a
**published** GitHub Release to point at (draft releases are not downloadable).

| Path | What |
| --- | --- |
| `homebrew/spacemux.rb` | Homebrew formula template for the CLI (builds from the tagged source with `cargo`) |
| `homebrew/spacemux-desktop.rb` | Homebrew cask template for the macOS desktop app (`.dmg`, Apple Silicon and Intel) |
| `scoop/spacemux.json` | Scoop manifest template for the Windows CLI zip |
| `winget/AsharkAi05.Spacemux*.yaml` | Winget manifest templates (version, installer and default locale) for the Windows CLI zip |
| `render-manifests.sh` | Fills version, tag and SHA256 placeholders from a directory of release files |

Render after a release build:

~~~sh
sh packaging/render-manifests.sh dist out/manifests
~~~

`dist` must contain the release files and `SHA256SUMS` (the release workflow
does this and uploads the rendered files as part of the
`spacemux-release-files` artifact). The version comes from `Cargo.toml`, and
the source tarball hash for the Homebrew formula is fetched from
`https://github.com/ashark-ai-05/spacemux/archive/refs/tags/v<version>.tar.gz`,
so render the formula only after that tag exists. Use `--source-sha256 HASH`
to supply it offline.

Placeholders use `@NAME@` so the templates never contain a commit SHA.
