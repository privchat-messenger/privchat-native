# Contributing

Bug reports, questions and patches are welcome, in English or Spanish, on any
of the three sites where the code is published (Codeberg, GitHub, GitLab).

## Reporting a bug

Open an issue with the platform, the app version (shown in Settings), what you
did, what you expected and what happened. Do not paste your invitation, your
`.onion` address or your conversations. Security issues go by email: see
[`SECURITY.md`](SECURITY.md).

## Sending a patch

1. Build and run the tests first (`BUILDING.md` in `privchat-core`).
2. Keep one change per pull request, against the repository that holds the
   module you are changing.
3. Add a test when you fix a bug or add behaviour.
4. Anything that changes what travels between two devices has to keep working
   with the versions already installed. Open an issue to discuss it first.
5. Sign off your commits (`git commit -s`). It certifies the
   [Developer Certificate of Origin](https://developercertificate.org/): you
   wrote the change, or have the right to contribute it under the GPL-3.0-or-later.

These repositories receive one snapshot per release. An accepted patch is
applied to the development tree and appears here with the next release, with
credit to its author in the release notes.

## Style

- Code and comments follow the language and style of the file around them.
- Interface texts live in the resource files, in four languages (Spanish,
  English, Russian, Chinese). If you only know one, add that one and say so.
- New dependencies need a reason: every library is one more thing to audit.
  Their checksums go in `gradle/verification-metadata.xml` or `Cargo.lock`.
