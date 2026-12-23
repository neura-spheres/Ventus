# Signing Ventus installers with SignPath Foundation

The [release workflow](../.github/workflows/release.yml) requests Authenticode signing for
the stable `Ventus-Setup-<version>.exe` installer only. The app, Legacy Mode helper,
bundled tools, prereleases and local builds do not receive individual signatures from this workflow.
With a Foundation certificate, Windows shows **SignPath Foundation** as publisher.
[SmartScreen can still warn about new downloads](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation).

## Foundation application

Review the [Foundation conditions](https://signpath.org/terms) before [applying](https://signpath.org/apply).
Confirm MFA, review and signing roles, bundled software eligibility, and privacy disclosures.
The installer includes the Microsoft WebView2 bootstrapper and third-party media tools.
Confirm how these are covered with the Foundation. Publish a **Code signing policy** on the
homepage and download pages with the required attribution, team members or groups and
privacy policy. Describe the current signing status accurately while approval is pending.

## Connect the approved project

1. Follow [SignPath's GitHub integration guide](https://docs.signpath.io/trusted-build-systems/github).
   Link the GitHub.com trusted build system to the Ventus project and grant the SignPath
   GitHub App access to `neura-spheres/Ventus` for audit log evaluation.
2. Use a release policy with manual approval and the approved certificate. Give the CI user
   submitter access only. Keep signing approval with designated human approvers.
3. Configure the installer artifact using [signpath-installer.xml](signpath-installer.xml).
   GitHub uploads a ZIP containing one installer. The workflow passes the stable version
   from `config.yaml` as the required `version` parameter. Keep the XML in SignPath in sync
   with this file. The workflow uses the signing action's default GitHub connector.
   Check the first request with SignPath before approving. Inno Setup can pad the product
   name and text version with spaces. If the comparison fails, ask SignPath to confirm
   the metadata format for the installer and retain both restrictions.
4. Copy the actual identifiers from SignPath into [Actions secrets](https://github.com/neura-spheres/Ventus/settings/secrets/actions)
   and [Actions variables](https://github.com/neura-spheres/Ventus/settings/variables/actions).
   The example slugs below only work if they match the project. Enter the token directly
   in GitHub and keep it out of source files, logs and chat.

| Type | GitHub name | Value from SignPath |
| --- | --- | --- |
| Secret | `SIGNPATH_API_TOKEN` | CI submitter's API token |
| Secret | `SIGNPATH_ORGANIZATION_ID` | Organization GUID |
| Variable | `SIGNPATH_PROJECT_SLUG` | Project slug, e.g. `ventus` |
| Variable | `SIGNPATH_SIGNING_POLICY_SLUG` | Release policy slug, e.g. `release-signing` |
| Variable | `SIGNPATH_INSTALLER_ARTIFACT_CONFIG_SLUG` | Installer configuration slug, e.g. `installer` |

---

## Cutting a release

1. Ensure the reviewed workflow is in the release commit. Set a new stable version in
   `config.yaml` and push the matching `vMAJOR.MINOR.PATCH` tag through the release process.
2. Check the commit, tag, build origin and installer metadata in SignPath before approving.
   The workflow waits up to one hour and checks the downloaded signature with Windows
   before publishing. A rerun of an older workflow keeps its original workflow definition.
   If the hour runs out first, the run fails and nothing is published. Rerun the failed job from
   the same tag, then approve the new signing request. It is a fresh build, so ignore the old one.

---

## Test checklist: clean second machine with old Ventus installed

Verify the in-place auto-update before announcing a release.

1. On a second PC that already has an **older** Ventus installed, open it and note open tabs /
   bookmarks.
2. Trigger the in-app update (or wait for the check). It downloads `Ventus-Setup-<new>.exe` and
   applies it silently.
3. After the app relaunches, confirm:
   - [ ] The installer's Digital Signatures tab shows the expected publisher and a valid signature.
   - [ ] App reopens on its own (auto-update relaunch worked).
   - [ ] Bookmarks, history, settings, and session are preserved.
