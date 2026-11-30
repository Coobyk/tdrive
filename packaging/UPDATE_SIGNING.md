# TDrive update signing and rollback operations

TDrive release artifacts are described by `tdrive-update-manifest.json`. The
manifest is canonicalized and Ed25519-signed; clients verify the signature with a
public key embedded in `tdrive_core.dll` before they trust any version, URL, size,
or SHA-256 in it. A downloaded artifact is installed only when its exact size and
SHA-256 match the signed manifest.

The private key must never be committed, printed by CI, or stored in the repository.

## One-time key setup

1. Build the signing tool on a machine you control:

   ```sh
   cargo build --release --locked --no-default-features --bin tdrive-update-manifest
   ```

   On Windows the resulting tool is `target\release\tdrive-update-manifest.exe`;
   on Linux/macOS it is `target/release/tdrive-update-manifest`.

2. Generate a new keypair locally:

   ```sh
   target/release/tdrive-update-manifest keygen
   ```

   The command prints two values:

   - `TDRIVE_UPDATE_SIGNING_KEY`: 64 lowercase hex characters; this is the raw
     32-byte private signing seed. Treat it as a secret.
   - `TDRIVE_UPDATE_PUBLIC_KEY`: 64 lowercase hex characters; this is the public
     key. It is not a secret.

3. Store the private key in GitHub:

   1. Open the repository in GitHub.
   2. Go to **Settings → Secrets and variables → Actions**.
   3. Select **New repository secret**.
   4. Use exactly this name: `TDRIVE_UPDATE_SIGNING_KEY`.
   5. Paste only the 64 hex characters following `TDRIVE_UPDATE_SIGNING_KEY=`
      (not the variable name or `=`).
   6. Save the secret.

   After saving it, clear the terminal scrollback or close the terminal if your
   terminal records sensitive output. Do not email, commit, paste into an issue,
   or otherwise copy the private key anywhere else.

4. Embed the public key in client builds:

   - Open `src/update_manifest.rs`.
   - Replace the zero placeholder value of `EMBEDDED_UPDATE_PUBLIC_KEY_HEX` with
     the 64 hex characters following `TDRIVE_UPDATE_PUBLIC_KEY=`.
   - Commit that public-key change. The private key must not appear in the diff.

   The placeholder is intentionally non-functional. Until it is replaced, clients
   correctly refuse every automatic update.

5. Run the release workflow normally. The `publish` job builds the signer, scans
   the merged `tdrive-*` release artifacts, generates `tdrive-update-manifest.json`,
   signs it with `TDRIVE_UPDATE_SIGNING_KEY`, and uploads it with the other release
   assets. If the secret is absent, the release fails before publishing rather than
   producing an unsigned manifest.

## Local signing verification

To test the tooling without GitHub Actions, place release files in a directory and
run `packaging/sign-update-manifest.sh` with the private key in the environment:

```sh
TDRIVE_UPDATE_SIGNING_KEY=<64-hex-private-key> \
packaging/sign-update-manifest.sh \
  --version 0.0.0-test \
  --tag v0.0.0-test \
  --artifacts-dir /path/to/artifacts \
  --out /path/to/artifacts/tdrive-update-manifest.json \
  --tool target/release/tdrive-update-manifest \
  --base-url https://github.com/Coobyk/tdrive/releases/download/v0.0.0-test \
  --changelog-url https://github.com/Coobyk/tdrive/releases/tag/v0.0.0-test
```

Then verify it with the public key:

```sh
target/release/tdrive-update-manifest verify \
  --manifest /path/to/artifacts/tdrive-update-manifest.json \
  --public-key <64-hex-public-key>
```

Remove any test artifacts afterward; do not upload test signatures to a real release.

## Key rotation

Rotation uses two releases and never puts a private key in the manifest.

1. Generate the next keypair with `tdrive-update-manifest keygen` on a machine you
   control. Keep `NEXT_PRIVATE` secret.
2. Before making the bridge release, add a repository **variable** (not necessarily
   a secret, because it is a public key) named `TDRIVE_UPDATE_NEXT_PUBLIC_KEY` with
   the next public key. The release workflow passes it to the signer.
3. Publish one bridge release still signed by the current private key. Its manifest
   contains a `next_key` record signed by the current key. Clients that verify this
   release pin both the current key and the announced next key in their local update
   trust store.
4. Replace the `TDRIVE_UPDATE_SIGNING_KEY` secret value with `NEXT_PRIVATE` and
   remove `TDRIVE_UPDATE_NEXT_PUBLIC_KEY` unless rotating again.
5. Publish the next release. It is signed by the new key; clients that learned it
   from the bridge release promote it to their current trust root.

Clients that skip the bridge release cannot leapfrog directly to a release signed
only by the new key. They must install the bridge release (or a current installer)
once. Publish the bridge release in the normal channel well before switching the
secret so most clients receive it.

## Rollback behavior

For installed WinUI copies, the client copies the existing installation payload to
`%APPDATA%\tdrive\updates\staging\.previous` before starting the replacement
installer. The installer builds a sibling `.installing` directory and swaps it into
place only after extraction succeeds.

After the first launch of the new version, the application has 15 minutes and at
most three launch attempts to write the first-run success marker. If the marker is
not written, the next launch prepares a detached rollback script, exits, restores
`.previous` into the install directory, and relaunches the previous version. The
state file is `%APPDATA%\tdrive\updates\rollback-state.json`.

Portable single-file executables do not replace their own download in-place and
therefore do not use the installed-copy rollback transaction.
