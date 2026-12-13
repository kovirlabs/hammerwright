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
  with the upload's number and a hash of what is being sent. No file name, no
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
| `POST <id>/finish/` | `{"alt": "..."}` or nothing | `200`, the file as JSON (`id`, `url`, `edit`, ...) |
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
`url`, `srcset`, `width`, `height`, `alt`, `mime`, `variants`. A content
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
```
