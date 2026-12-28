+++
title = "Media"
description = "Uploads checked by their content, metadata removed, responsive image copies, and the image and gallery components."
weight = 16
+++

The `media` feature (in the `cms` and `app` presets) adds a media library:
uploads in the admin (**Media**), `engine media add` on the command line,
file fields in [forms](/docs/forms/#file-uploads), and the `media()` template
function with the `image` and `gallery` components.

```toml
[media]
dir = "data/media"     # relative to the site folder; keep it out of git
max_mb = 10            # largest upload
max_megapixels = 40    # largest image (decompression bombs are refused)
widths = [320, 640, 960, 1280, 1920]   # resized copies for srcset
jpeg_quality = 82
withdraw_expired = false   # true: take files off the site when their rights end
```

## What happens to an upload

- **The content decides the type**, not the file name or the browser's
  `Content-Type`: JPEG, PNG, GIF, WebP and PDF are accepted, by their first
  bytes. SVG, HTML and XML are refused with a message (an SVG can carry
  script), and so is everything else.
- **Size limits** apply while the upload is read (413 above `max_mb`), and
  the pixel limit is checked from the image header before any pixels are
  decoded.
- **The engine makes the file name**: `<id>/<words>.<ext>`, the words taken
  from the uploaded name (lowercase letters, digits, `-`), the extension from
  the detected type. `../../etc/Photo.php.JPG` becomes `photo-php.jpg`. No part
  of a stored path comes from the request.
- **Metadata is removed**: JPEG, PNG and WebP are decoded and written again,
  which drops EXIF (GPS position, camera serial numbers), XMP and comments,
  after applying the EXIF rotation. GIFs keep their bytes (re-encoding would
  lose animation; GIF has no EXIF). PDFs are stored as uploaded and always
  downloaded, never shown in the browser.
- **Resized copies** for each of `widths` smaller than the original are
  written next to it at upload time (GIF copies are PNG).

## What you can say about a file

Each file's page in the library has a description (alt text), a title, a
caption, a credit, keywords, a licence or rights note, the last day it may be
used, and a focal point. Templates get the description, title, caption and
credit; the rights note and the keywords are for editors only.

### The focal point

The focal point is the part of a picture that stays in view when a template
crops it. Tap the picture to set it, or type the two numbers (percent from the
left and from the top). Without one, the centre is used. Changing it rewrites
the published pages that show the file.

A template asks for a shape with `ratio`, see [in templates](#in-templates).

### Renditions

A site can name the sizes and crops it uses, so templates and editors speak of
a "card" and not of numbers:

```toml
[media.renditions]
card = { ratio = "4:3", width = 640 }
hero = { ratio = "16:9" }
logo = { width = 400 }
```

`ratio` is the shape, cut around the focal point (left out: the whole picture);
`width` is the widest copy (left out: the widest of `widths`). Give at least
one. Smaller copies are made at each of `widths` below that. A site can have 24
renditions; a name is up to 40 of `a-z`, `0-9`, `-` and `_`.

A picture's page lists the site's renditions. Each is made the first time a
page or that list asks for it, and kept under a name with a hash of the file's
contents, the shape, the focal point and the `[media]` settings that shape it.
So nothing is made twice, an address never changes its contents, and moving the
focal point gives new copies. The old ones are removed a day later.

### When the rights end

A file with a **May be used until** date is usable through that day (UTC).
Files whose rights have ended, or end within 30 days, are marked in the
library and in the picker of a `media` field, and listed under **Expiring**
(`/admin/media/?filter=expiring`).

**By default that is all that happens**: an expired file stays on the site
until someone acts, so a wrong date never breaks a page. To take such files
off the site by themselves:

```toml
[media]
withdraw_expired = true
```

`engine serve` then looks every ten minutes, and at once when a file is saved.
An expired public file's address and all its copies answer `410 Gone`,
`media()` returns nothing for it (its pages are written again without it), its
copies are removed from the bucket, and each withdrawal is written to the
server's log. The file itself is kept in `withdrawn/` in the media folder and
can still be downloaded in the admin. A later date, an empty one, or turning
the setting off puts it back. Browsers and proxies may keep a copy they
already have, since files are cached for a year.

### Where a file is used

A file's page lists the content items that use it: in a `media` field (the
item's own or a block's), or by its address (`/media/<id>/...`) in any text.
Drafts count, also one staged over a published page (the list then says
"staged, not live yet"); older revisions don't, and neither do templates that
name a file themselves. Deleting a file that is in use asks first.

The list is updated with every save, in the same transaction, and built by
`engine serve` the first time and when the content types change. After
changing items directly in SQL, run `engine media reindex`.

## Finding files

**Media** has a search over names, titles, descriptions, keywords, captions
and credits. All words must match, and the start of a word is enough. The
filters narrow it further: folder (with the folders in it), one whole keyword,
type, where the rights stand (ended, ending in the next 30 days, no end), and
rights that end on or before a day. The address holds the filters, so a search
can be bookmarked. This search is separate from the site's own: what editors
write about files is never found by visitors.

### Folders

**Folders** shows the tree. A folder can be renamed or moved with everything in
it, up to 8 deep and 1,000 in all, and deleted once it is empty. Folders are for
editors only: moving a file changes neither its address nor any page.

### Changing many files

**Select files** puts a box on each file and a bar at the bottom of the screen:
move to a folder, add or remove a keyword, set the end of the rights, the
rights note and the credit. A change goes to **the ticked files** on the page
or to **all files that match** the search, on every page of it. The bar shows
how many those are; if that number has changed by the time you press the
button, nothing is changed and the new list is shown. One change takes at most
5,000 files, and applies to all of them or none.

## Uploading several files

Choose up to 100 files at once. They go one after the other, each checked like
a single one. **Folder, keywords and rights** holds what every file gets,
together with the description. A file the server refuses is listed at the end
with the reason and doesn't hold up the others. Cancel stops the rest; files
already uploaded stay. After a reload, choose the same files again: those that
were done are skipped. Without JavaScript the form takes one file.

## Uploading from a phone

The **Media** page is made for slow and broken connections:

- **An upload continues.** When the connection is lost, the page tries again
  by itself, with growing waits, and goes on where the server stopped. Pause,
  Continue and Cancel are on the page. After about two minutes without a
  connection it waits for Continue.
- **After a reload,** or when the phone closed the page, choose the same file
  again within 24 hours and the upload goes on. Another file starts a new
  upload and removes the unfinished one.
- **Large photos are made smaller first,** on the phone: JPEG, PNG and WebP
  files of 256 KB or more are resized to the widest of `widths` and to
  `max_megapixels`, and written with `jpeg_quality`. Photos are turned
  upright and never enlarged. The original is sent when the result wouldn't be
  smaller, when the browser can't do it, or when you tick **Send the
  original**. GIFs and PDFs are always sent as they are.
- **What the browser keeps:** one cookie (`hammerwright_upload`, 24 hours)
  with the upload's number and a hash of what is being sent, and with several
  files a short hash for each one that is done. No file name, no
  picture, no token. Signing out clears it, so a shared phone keeps nothing.
  Continuing after a reload needs HTTPS (or `localhost`).

Without JavaScript the form sends the original in one request. Either way the
server runs every check above.

## Uploads that continue

The page's script sends a file in parts and goes on where a lost connection,
or a restart of the engine, left off. Other scripts in the admin can do the
same.

The requests are the core of the [tus protocol](https://tus.io/protocols/resumable-upload)
1.0 with its creation, expiration and termination extensions, and one of our
own to finish. Each needs the signed-in session, the right to use the media
library, the session's CSRF token in `X-CSRF-Token` and, except for
`finish/`, `Tus-Resumable: 1.0.0`.

| Request to `/admin/api/media/uploads/` | Send | Answer |
| --- | --- | --- |
| `POST` | `Upload-Length` (bytes), `Upload-Metadata: filename <base64>` | `201`, `Location` |
| `HEAD <id>/` | | `200`, `Upload-Offset`, `Upload-Length`, `Upload-Expires` |
| `PATCH <id>/` | `Upload-Offset`, `Content-Type: application/offset+octet-stream`, the bytes | `204`, the new `Upload-Offset` |
| `POST <id>/finish/` | `{"alt": "..."}`, also `title`, `caption`, `credit`, `keywords`, `rights_note`, `rights_expires`, `folder` (its number); or nothing | `200`, the file as JSON (`id`, `url`, `edit`, ...) |
| `DELETE <id>/` | | `204` |

- **The answer's `Upload-Offset` counts**, not what was sent: a request is
  ended after 20 seconds without a byte or 60 seconds in all, and what
  arrived is kept. Send parts that take a few seconds each.
- **After a lost answer**, ask with `HEAD` and go on from there. Bytes sent
  for another place are refused with `409` and the right `Upload-Offset`;
  they never change the file, also when two requests arrive at once.
- **`finish/` runs all the checks above.** Until then the file is in no list
  and has no address. Sent again after a lost answer, it returns the same
  file. A file that is refused (`415`, `413`) is deleted; after a `503` or
  `507` the parts stay, so `finish/` can be tried again. `423` means it is
  being finished right now: ask again in two seconds.
- **Limits:** `max_mb` (`413`), 10 unfinished uploads per account and 100
  per site (`429`), and the [storage floor](/docs/operations/#the-storage-floor)
  (`507`). At an account's limit, its longest idle upload makes way once
  nothing was added to it for an hour.
- **Abandoned uploads are removed** 24 hours after the last byte, or after
  15 minutes when none arrived. `404` means an upload is gone (or is
  somebody else's): start again.

Errors are JSON: `{"error": {"status", "code", "message"}}`. The parts are
kept in `partial/` in the media folder, which is never served and needs no
backup.

## How files are served

Public files are at `/media/<id>/<name>.<ext>` and their copies at
`/media/<id>/<name>-<width>.<ext>`, answered by `engine serve` (or by Caddy,
see [deployment](/docs/deployment/#media)). Every response has
`X-Content-Type-Options: nosniff` and a `Content-Security-Policy` with
`sandbox`, so even a file a browser decided to render as a page could not run
script on the site; PDFs come with `Content-Disposition: attachment`. Files
never change after upload (a new upload gets a new number), so they are
cached for a year.

Form attachments are **private**: they live in a separate folder, have no
public URL, and are downloaded from the admin by people who may read
submissions.

With the bucket publish target (`[publish] target = "s3"`), public files and
their copies are also uploaded to the bucket under `media/` when they are
added, and removed from it when they are deleted, so the CDN serves
`/media/`; private files stay on disk only. See
[publishing to a bucket](/docs/buckets/#what-goes-where).

## Visitors' files: quarantine, scans and their own origin

Files visitors send through a form's file field are private, and each one
is held in **quarantine** when it is stored: nobody can download it, not
even from the admin, until it is cleared. A passing malware scan clears it
at once; otherwise a moderator releases it from **Moderation**
(`/admin/moderation/`).

The scan is optional and off by default. Point it at a ClamAV daemon:

```toml
[media]
clamav = "tcp://127.0.0.1:3310"   # or "unix:/run/clamav/clamd.ctl"
```

Every upload is then scanned before it is decoded. A match is refused. If
the daemon cannot answer, an editor's upload is refused with "try again"
and a visitor's is kept in quarantine for a person to look at.

Give visitors' files a host name of their own, so a file can never act as
your site or its administrators:

```toml
[media]
user_content_url = "https://files.example-usercontent.org"
```

Point that name at the same server (a second site block in Caddy with the
same `reverse_proxy`). The admin's download links then go there, signed
for one file and five minutes; that host serves nothing else. The links
are signed with the site key, so `ENGINE_SECRET_KEY` (or
`[auth] secret_key_file`) must be set. Use a separate registrable domain,
not a subdomain of your site, so cookies can never be shared. Without
`user_content_url`, files are downloaded from the admin with strict
headers: a `sandbox` Content-Security-Policy, `nosniff` and
`Content-Disposition: attachment`.

## In templates

`media(id)` returns the file (or nothing for a missing or private one):
`url`, `srcset`, `width`, `height`, `alt`, `title`, `caption`, `credit`,
`mime`, `variants`. A content
type can have a `media` field (a library number, chosen from a list in the
admin):

```toml
[[fields]]
name = "cover"
type = "media"
```

```jinja
{% set cover = media(page.cover) %}
{% if cover %}{{ component("image", image=cover, sizes="(min-width: 60rem) 56rem, 100vw") }}{% endif %}
{{ component("gallery", images=[media(3), media(4), media(5)]) }}
```

`media(id, rendition="card")` returns the picture as one of the site's
[renditions](#renditions); a name the site doesn't have is an error.
`media(id, ratio="16:9")` returns the picture cropped to that shape around its
[focal point](#the-focal-point), with a `srcset` of its own:

```jinja
{{ component("image", image=media(page.cover, ratio="16:9"), sizes="100vw") }}
```

A ratio is two whole numbers from 1 to 100. The copies are made when a page
first asks for them and kept next to the original; pictures are never
enlarged. A file can have crops in up to 24 ratios, so write the ratio in the
template and never take it from a request. If a crop can't be made, the whole
picture is shown and the reason is in the server's log. PDFs ignore `ratio`.

`image` writes one `<img>` with `srcset`, `sizes`, `width`, `height`,
`loading="lazy"` and `decoding="async"` (in a `<figure>` with a `caption`);
`alt` defaults to the file's description, and `alt=""` marks decoration.
`gallery` is a grid of linked figures. Both also take plain `src`/`srcset`
values, so they work on static sites without the media feature.

Pages record the tag `i:media:<id>`: changing a file's description or
deleting it rewrites the published pages that show it.

## Command line

```sh
engine media add --site . photo.jpg --alt "The forge at dusk"   # prints its number
engine media list --site .
engine media reindex --site .     # after changing content directly in SQL
```
