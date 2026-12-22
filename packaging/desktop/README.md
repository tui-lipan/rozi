# Desktop release packages

The Release workflow builds a separate DMG for Apple Silicon and Intel, and a per-user x64 MSI
for Windows. The separate DMGs each carry only the binaries for that architecture. WiX builds
the MSI so Windows Installer owns installation, rollback, upgrades, shortcuts, and removal.

Run Release manually on a branch, or open a pull request changing the packaging files, to
download unsigned installers from the `desktop-installer-*` workflow artifacts. A tag uses the
protected `release` environment for signing. Configure all secrets for a platform together.
Partial configuration or failed signing stops the release. A platform with no signing secrets
ships installer filenames ending in `-unsigned`.

The workflow hashes the final installers after platform signing. GitHub build provenance signs
the installers and `rozi-desktop-installers.sha256`. All five desktop archives (Linux x64/ARM64,
macOS ARM64/x64, and Windows x64) use the signed relswap desktop manifest (`rozi-desktop-release.json`).
[Installation and updates](../../docs/installation.md#install-the-native-window).

## macOS signing

Add these secrets to the protected GitHub `release` environment.

| Secret | Value |
| --- | --- |
| `APPLE_DEVELOPER_ID_P12` | Single-line base64 of a password-protected Developer ID Application certificate and its private key exported from Keychain Access as a `.p12`. |
| `APPLE_DEVELOPER_ID_P12_PASSWORD` | Password for the export. |
| `APPLE_NOTARY_KEY_ID` | Key ID of the App Store Connect team API key used for notarization. |
| `APPLE_NOTARY_ISSUER_ID` | Issuer ID shown alongside the team keys in App Store Connect. |
| `APPLE_NOTARY_KEY` | Full contents of the downloaded `AuthKey_<KEY_ID>.p8` file. |

Generate a Developer ID Application certificate in the Apple Developer portal and install it
in the keychain holding its private key. Use Keychain Access to export the certificate with
its private key, then run `base64 -i developer-id.p12 | tr -d '\n'` to prepare the secret.
Use a team key with the Developer role or higher for notarization. The runner imports the
certificate into a temporary keychain and removes the keychain and credentials at the end.
The app and CLI use hardened runtime without extra entitlements.

To rotate, export the replacement certificate and replace both P12 secrets together. Create a
new team API key and update the key ID, issuer ID if needed, and key contents together. Verify
the replacement signs and notarizes before retiring the old credentials. Preserve old Developer
ID certificates used by published installers unless Apple requires revocation.
[Apple Developer ID](https://developer.apple.com/support/developer-id/).
[Notarize macOS software](https://developer.apple.com/documentation/security/notarizing_macos_software_before_distribution).

## Windows signing

After SignPath Foundation approval, connect the repository and restrict the signing policy to
the tagged Release workflow. Set `SIGNPATH_API_TOKEN` and `SIGNPATH_ORGANIZATION_ID` as secrets
in the GitHub `release` environment. Set these Actions variables in the same environment.

| Variable | Value |
| --- | --- |
| `SIGNPATH_PROJECT` | Project slug. |
| `SIGNPATH_POLICY` | Signing policy slug. |
| `SIGNPATH_PAYLOAD_CONFIGURATION` | Configuration that Authenticode-signs `rozi.exe`, `rozi-desktop.exe`, and `rozi-desktop-launcher.exe` inside the uploaded artifact. |
| `SIGNPATH_INSTALLER_CONFIGURATION` | Configuration that Authenticode-signs the single `.msi` inside the uploaded artifact. |

The MSI includes the signed executables. The existing Microsoft ConPTY files keep their
vendor signatures. Both SignPath requests must return valid, timestamped Authenticode signatures.
If the policy requires approval, approve both requests in SignPath while the job is waiting.

Rotate the token by creating a replacement for the signing submitter, updating the secret,
then revoking the old token after a successful signed run. Update the slug variables together
if you replace the project, policy, or configuration.
[SignPath GitHub integration](https://docs.signpath.io/trusted-build-systems/github).
[SignPath artifact configuration](https://docs.signpath.io/artifact-configuration/).
