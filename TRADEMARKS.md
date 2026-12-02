# Trademarks and Crafted Audio brand assets

Open Soundcheck MT is free software under the GNU General Public License,
version 3 or later ([`LICENSE`](LICENSE)). That license covers the program's
code and its own assets. It does **not** cover the Crafted Audio name and
logo, as set out below.

## 1. The Crafted Audio name and logo

"Crafted Audio" and the Crafted Audio logo (a copper ring around six
vertical bars, alone or with the "Crafted Audio" wordmark) are trademarks of
Crafted Audio.

As an additional term under section 7(e) of the GNU GPL version 3, this
license grants **no rights under trademark law** to use the Crafted Audio
name or logo. This applies however the logo appears: as an image file, in a
banner or social preview, or drawn by program code.

You may use the name to say truthfully where your work comes from, for
example "based on Open Soundcheck MT by Crafted Audio". You may not use the
name or logo in a way that suggests Crafted Audio made, endorses or supports
your version.

## 2. Crafted Audio logo files

The files in [`assets/brand/crafted-audio/`](assets/brand/crafted-audio/)
are Copyright © Crafted Audio, all rights reserved. They are **not**
licensed under the GPL. You may keep them, unchanged, in copies and forks of
this repository. You may not use them in anything else you distribute. They
are not built into the program.

## 3. If you distribute a modified version

Remove or replace the Crafted Audio branding:

- the About window and the top-bar mark: [`crates/osmt-app/src/brand.rs`](crates/osmt-app/src/brand.rs);
- the Windows file details (`CompanyName`) in [`crates/osmt-app/build.rs`](crates/osmt-app/build.rs) and [`crates/osmt-cli/build.rs`](crates/osmt-cli/build.rs);
- the macOS bundle identifier `org.craftedaudio.…` in [`.github/workflows/release.yml`](.github/workflows/release.yml);
- the banner and social preview in [`assets/brand/`](assets/brand/), which show the Crafted Audio logo.

**Keep the copyright notices** ("Copyright © Crafted Audio and
contributors"). The GPL requires them, and stating who holds copyright is
not use of the trademark.

## Other trademarks

ASIO is a trademark and software of Steinberg Media Technologies GmbH.
