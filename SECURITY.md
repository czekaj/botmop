# Security and data loss

If a cleanup may have removed the wrong files, run `botmop pause` and preserve the state directory. Check `botmop history` before running another build. Check staging and macOS Trash for the receipt ID. Preserve the item while you investigate. See [recovery](docs/safety.md#recovery).

Please report a vulnerability privately through [GitHub security advisories](https://github.com/czekaj/botmop/security/advisories/new) when available. If private reporting is unavailable, open a public issue asking for a private contact channel. Keep sensitive details out of the issue.

Include the Botmop version, OS, filesystem, Git version, relevant command and a minimal synthetic reproduction. Never attach a real journal, raw session payload, token, credential or private checkout.

Botmop assumes a trusted local user account, trusted executables and dedicated repositories. Process checks are snapshots. A concurrent writer, malicious same-user process or offline job can escape observation. Run automation only within that boundary.

## Verify a download

GitHub builds each download on the [releases page](https://github.com/czekaj/botmop/releases) from this repository and signs a record of the build. To check a file before you run it, use the [GitHub CLI](https://cli.github.com/). Replace the file name with the one you downloaded.

```sh
gh attestation verify botmop-0.2.4-aarch64-apple-darwin.tar.gz --repo czekaj/botmop
```

The command fails for a file that this repository’s release didn’t build. Homebrew checks each download against a checksum from the same release.
