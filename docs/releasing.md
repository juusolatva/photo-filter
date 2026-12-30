# Releasing

[`release-binaries.yml`](../.github/workflows/release-binaries.yml) builds Linux and Windows
x86_64 packages. Pull requests and `main` get them as workflow artifacts (kept 14 days); a
`vX.Y.Z` tag also drafts a GitHub release. Nothing is public until the draft is published.

1. In a pull request, set `version` under `[workspace.package]` in `Cargo.toml` and run
   `cargo update --workspace` to update `Cargo.lock`. Merge it. (The first release, v0.1.0, needs
   no change: the version is already 0.1.0.)
2. Wait for CI to pass on that `main` commit; the release workflow does not run the tests.
3. Tag it and push the tag:
   `git fetch && git tag -a vX.Y.Z -m "Photo Filter Studio vX.Y.Z" origin/main && git push origin vX.Y.Z`.
4. The workflow checks the tag against `Cargo.toml` and `main`, builds, checks that each package
   starts, and drafts the release with the packages, their `.sha256` files and generated notes.
   If it fails, fix the cause. A failed or cancelled upload can leave an incomplete draft: look for
   one on the Releases page (`gh release list` shows drafts too) and delete it
   (`gh release delete vX.Y.Z`). Then delete the tag (`git push --delete origin vX.Y.Z`,
   `git tag -d vX.Y.Z`) and tag again.
5. Run the [manual checklist](manual-testing.md) with the draft's packages, review the notes and
   publish.

The startup checks use software GPUs (lavapipe in an Ubuntu 22.04 container, WARP on the Windows
runner). They show that the app opens its window, not that native dialogs, real GPU drivers or
Wayland work.
