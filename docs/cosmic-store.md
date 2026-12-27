<!-- SPDX-License-Identifier: MPL-2.0 -->
# The COSMIC Store listing

The app's Store page comes from
[`io.github.cosmic_ext_nightlight.metainfo.xml`](../data/io.github.cosmic_ext_nightlight.metainfo.xml).
This covers what to watch for when you edit it. To send a new version to the
Store, see [flatpak/README.md](../flatpak/README.md#update-the-cosmic-store).

## Rules for the metainfo file

The Store only supports part of the AppStream format. `appstreamcli validate`
won't warn you about any of these:

| Keep | Otherwise |
| --- | --- |
| Both `<developer_name>` and `<developer>` | The Store only shows the older `<developer_name>`. Without it, the page credits "Night Light for COSMIC Developers". |
| `<id>com.system76.CosmicApplet</id>` under `<provides>` | The app disappears from the Applets page. |
| The newest `<release>` first | The Store shows the first one as the current version. With none, it shows no version or date. |
| Only `<p>`, `<ul>`, `<ol>` and `<li>` in descriptions | Any other tag, such as `<a>`, can blank the whole description. So can an XML comment. `<b>`, `<em>` and `<code>` are allowed but show as plain text. |
| `<icon type="stock">` with our own icon name | Icon names from a theme look different, or are missing, on other systems. |

## Checking your changes

```sh
appstreamcli validate --pedantic --explain data/io.github.cosmic_ext_nightlight.metainfo.xml
desktop-file-validate data/*.desktop
```

The validator says `developer_name` is deprecated. That's expected, so leave the
tag in.

To see how the Store reads the file, look at
[`src/app_info.rs`](https://github.com/pop-os/cosmic-store/blob/master/src/app_info.rs)
for the parsing and
[`src/view.rs`](https://github.com/pop-os/cosmic-store/blob/master/src/view.rs)
for the page layout.

## The app ID

The ID is `io.github.cosmic_ext_nightlight`. Before 0.7.0 it was
`io.github.cosmic_nightlight`, which made the app sound like an official part of
COSMIC. [The Store's reviewers asked for a change](https://github.com/pop-os/cosmic-flatpak/pull/392).

- **Don't change it again.** To flatpak, a new ID is a different app, so
  existing installs would stop getting updates.
- **Keep the `cosmic-ext-nightlight` GitHub organization.** An `io.github.<name>` ID
  belongs to whoever owns that GitHub name. The repo itself can live anywhere.
- **Flathub won't accept it.** Flathub needs
  [four parts](https://docs.flathub.org/docs/for-app-authors/requirements) in an
  `io.github` ID, and this one has three.

## Screenshots

The Store loads the screenshots from this repo's `main` branch, so moving or
renaming the files in `docs/screenshots/` breaks the page.

If the repo is ever renamed, update the links in the metainfo file. GitHub
redirects the old address, but only until someone creates a repo with the old
name.
