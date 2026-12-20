# To do

Things to come back to. Nothing here is started.

## Give the app its own download page

The app's "Open download page" button and the README links open the GitHub
releases page directly. Point them somewhere else instead. Options discussed:

- A neutral-named GitHub organization that the repository is moved into.
- A page on a separate website. Either its buttons link to the release files,
  or the files are stored on that site too (then each release has to be copied
  there, automatically from the build if the host allows it).

Needed to start: the address the button should open, and how that site is
hosted.

Where the addresses live in the code: `RELEASES_PAGE` and `LATEST_URL` in
`rust/src/updates.rs`, plus the three download links near the top of
`README.md`.
