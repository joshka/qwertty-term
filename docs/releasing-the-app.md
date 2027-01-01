# Releasing the Mac app

Merging the release PR publishes the crates and makes the tag. The app is then built on a Mac with
Apple silicon, uploaded to the GitHub release, and installed by the cask in
[joshka/homebrew-tap](https://github.com/joshka/homebrew-tap).

1. Check out the tag `qwertty-term-v<version>`, and build the zip:

   ```sh
   cargo xtask package
   ```

2. Upload it:

   ```sh
   gh release upload qwertty-term-v<version> \
     target/qwertty-term-<version>-aarch64-apple-darwin.zip
   ```

3. Update the cask:

   ```sh
   gh workflow run bump-package.yml --repo joshka/homebrew-tap \
     --field package=qwertty-term --field version=<version>
   ```

The `Release app` workflow checks daily that the newest release has the zip, and fails until it is
uploaded.

## The certificate

The app is signed with a self-signed certificate, `qwertty-term release signing`. It isn't notarized,
so macOS blocks the first launch until the user clicks Open Anyway in System Settings > Privacy &
Security.

Use the same certificate for every release. Homebrew keeps the user's approval in an upgrade only if
the new app has the same signer, and macOS ties permissions, such as the one for the Documents
folder, to it too. With another certificate, users have to approve the app again.

To try the packaging without the certificate, use `cargo xtask package --sign -`.
