+++
title = "Accessibility conformance report"
description = "How the admin and the starter themes meet WCAG 2.2 A and AA, criterion by criterion, with what was tested, what fails and what still needs a person."
weight = 56
+++

Checked against commit
[`5c40018`](https://github.com/kovirlabs/hammerwright/commit/5c40018) of
`v0.1.3-identity` on 2027-01-01.

This report follows the layout of an Accessibility Conformance Report (the
completed form of the VPAT). It is the project's own assessment. No outside
auditor has tested Hammerwright, and **nobody has yet gone through it with a
screen reader for this report**. Criteria that need that are marked "Not
evaluated", not assumed to pass.

## Product and scope

| | |
| --- | --- |
| Product | Hammerwright, pre-1.0, at the commit above |
| Standard | WCAG 2.2, levels A and AA |
| Admin | `/admin/` and the engine's sign-in and account pages, in English unless a remark says otherwise |
| Themes | The starter themes `docs`, `business` and `dashboard`, with their sample content |
| Not covered | The control room; order, donation and organisation pages; the page that chooses among a SAML federation's universities; emails; your own templates and content; PDFs people upload |
| Contact | [Open an issue](https://github.com/kovirlabs/hammerwright/issues) |

A site you build is yours to check: run
[`engine check`](/docs/cli/#engine-check) on it.

## How it was evaluated

- [`scripts/check-a11y.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-a11y.sh):
  TagCheck over the HTML, and axe-core's WCAG 2.0, 2.1 and 2.2 A and AA
  rules in Chromium, in light and dark at a desktop width and in light at
  390 px. It covers the themes, and the admin signed in as an administrator,
  an editor and a developer, in English and eight other languages.
- [`scripts/check-phone.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-phone.sh):
  admin and sign-in pages at 360 and 390 px, left to right and right to
  left: targets of at least 44 px and no sideways scrolling. It does not
  cover the themes.
- Reading the templates and style sheets.

These pages are newer than the first version of this report. Both scripts open
them, with sample data that fills their lists:

- releases and their checks, workflows, the review queue, schedules and drafts
  staged over a live page;
- translations and their import, environments and shared content;
- media folders, rights and search;
- retention, legal holds, the archive and drafts kept by a hold;
- personal data (export and erasure) and consents;
- security settings: sign-in rules for each role, SCIM tokens and roles from
  groups (a role with limits on sections and languages: `check-phone.sh` only);
- registered apps, the page that asks whether an app may have access, and the
  apps a person has connected;
- a person's sessions, the export of their own data, and the passkey step after
  a provider's sign-in.

Both scripts passed on the date above: no axe-core violation and no TagCheck
error on any site `check-a11y.sh` lists, and no problem on any page
`check-phone.sh` visits.

Automated tools decide only part of WCAG. axe-core also reports elements it
cannot judge, and the script does not show those.

**Terms.** *Supports*: the criterion is met, or nothing on the pages is
subject to it (the remark says so). *Partially supports*: some pages or
functions do not meet it. *Does not support*: most do not. *Not evaluated*:
the evidence above does not settle it. No criterion is rated "Does not
support", but those not evaluated may still fail.

## Known problems

- **Focus ring contrast (1.4.11).** The ring is the primary colour at half
  strength. On a white page that computes to between 2.1:1 and 2.5:1 for
  the admin and the three themes; 3:1 is required.
- **Session end without warning (2.2.1).** A session ends after 2 hours idle
  or 12 hours in all, and the page does not warn or offer more time. An
  administrator can make both shorter for a role, down to 5 and 15 minutes.
- **Deleting without confirmation (3.3.4).** Redirects, media, form
  submissions, taxonomy terms, media folders, open releases and registered apps
  are deleted by one button, and cannot be restored. Content items ask first,
  and so do erasing a person, a shorter retention rule and undoing a release.
- **Filter results not announced (4.1.3).** The content list updates while
  you type, with no status message.
- **English in a translated admin (3.1.2).** Some messages and the whole
  visual editor are English in every language, and not marked as English.
- **One way to some pages (2.4.5).** Most settings pages are reached only
  from the navigation.

## Level A

| Criterion | Admin | Themes | Remarks |
| --- | --- | --- | --- |
| 1.1.1 Non-text Content | Supports | Supports | Checked by axe-core. List thumbnails are decorative, next to the file's name. Charts have a title and a data table. Whether a description is a good one is up to its author |
| 1.2.1 Audio-only and Video-only | Supports | Supports | No audio or video |
| 1.2.2 Captions (Prerecorded) | Supports | Supports | No audio or video |
| 1.2.3 Audio Description or Media Alternative | Supports | Supports | No audio or video |
| 1.3.1 Info and Relationships | Not evaluated | Supports | Markup passes axe-core and TagCheck. On narrow screens admin tables are laid out as cards, which can hide the table from a screen reader |
| 1.3.2 Meaningful Sequence | Supports | Supports | Source order is reading order |
| 1.3.3 Sensory Characteristics | Supports | Supports | Instructions name controls by their label |
| 1.4.1 Use of Color | Supports | Supports | Links in text checked by axe-core. Status is always text |
| 1.4.2 Audio Control | Supports | Supports | No audio |
| 2.1.1 Keyboard | Not evaluated | Not evaluated | Native links, buttons and fields; blocks in the visual editor can be moved with buttons or Alt and the arrow keys. Nobody has gone through every page by keyboard |
| 2.1.2 No Keyboard Trap | Not evaluated | Not evaluated | Dialogs, menus and the rich-text editor need a person |
| 2.1.4 Character Key Shortcuts | Supports | Supports | The visual editor's shortcuts need Ctrl, Cmd or Alt. The themes add none |
| 2.2.1 Timing Adjustable | Partially supports | Partially supports | See known problems. In the themes, only the dashboard's signed-in page is affected |
| 2.2.2 Pause, Stop, Hide | Supports | Supports | Nothing moves or refreshes by itself |
| 2.3.1 Three Flashes or Below Threshold | Supports | Supports | Nothing flashes |
| 2.4.1 Bypass Blocks | Supports | Supports | A skip link and landmarks on every page |
| 2.4.2 Page Titled | Supports | Supports | The page's title, then the site's name |
| 2.4.3 Focus Order | Not evaluated | Not evaluated | Needs a person, above all after parts of a page are replaced |
| 2.4.4 Link Purpose (In Context) | Supports | Supports | Repeated links such as "Edit" carry hidden text or sit in a labelled row |
| 2.5.1 Pointer Gestures | Supports | Supports | No multipoint or path gestures |
| 2.5.2 Pointer Cancellation | Supports | Supports | Actions run on release |
| 2.5.3 Label in Name | Supports | Supports | Checked by axe-core |
| 2.5.4 Motion Actuation | Supports | Supports | None |
| 3.1.1 Language of Page | Supports | Supports | Set on every page; checked in each admin language |
| 3.2.1 On Focus | Supports | Supports | Focus changes nothing |
| 3.2.2 On Input | Supports | Supports | The content list filters as you type; focus stays in the field |
| 3.2.6 Consistent Help | Supports | Supports | The admin offers no help link. The business theme's contact link is always in the navigation |
| 3.3.1 Error Identification | Supports | Supports | Errors are text, tied to their field. The themes' only field is a table filter |
| 3.3.2 Labels or Instructions | Supports | Supports | Every field has a label |
| 3.3.7 Redundant Entry | Supports | Supports | Nothing is asked twice, except typing back a recovery code, which is a security check |
| 4.1.2 Name, Role, Value | Not evaluated | Not evaluated | Names and roles pass axe-core as the page loads. State changes in the visual editor, menus, tabs and dialogs need a screen reader |

WCAG 2.2 removed 4.1.1 Parsing.

## Level AA

| Criterion | Admin | Themes | Remarks |
| --- | --- | --- | --- |
| 1.2.4 Captions (Live) | Supports | Supports | No live media |
| 1.2.5 Audio Description (Prerecorded) | Supports | Supports | No video |
| 1.3.4 Orientation | Supports | Supports | No page is locked to one orientation |
| 1.3.5 Identify Input Purpose | Supports | Supports | Name, email, password and code fields have `autocomplete` values. The themes ask for no personal details |
| 1.4.3 Contrast (Minimum) | Supports | Supports | axe-core finds no failure, in light or dark. Your own colours can change this |
| 1.4.4 Resize Text | Not evaluated | Not evaluated | Zoom is never blocked; 200% has not been looked at |
| 1.4.5 Images of Text | Supports | Supports | None |
| 1.4.10 Reflow | Not evaluated | Not evaluated | The admin passes at 360 px; the criterion asks for 320 px. The themes are not measured |
| 1.4.11 Non-text Contrast | Partially supports | Partially supports | See known problems. Borders, icons and charts have not been measured |
| 1.4.12 Text Spacing | Not evaluated | Not evaluated | axe-core only checks for inline styles that block it |
| 1.4.13 Content on Hover or Focus | Supports | Supports | Nothing appears on hover; menus open on a press |
| 2.4.5 Multiple Ways | Partially supports | Supports | Content is reached from the navigation, the dashboard and search; see known problems for the rest. Theme pages are linked from the navigation and from other pages |
| 2.4.6 Headings and Labels | Supports | Supports | By reading the templates |
| 2.4.7 Focus Visible | Supports | Supports | A 3 px ring on every focused control; its contrast is low (1.4.11) |
| 2.4.11 Focus Not Obscured (Minimum) | Not evaluated | Not evaluated | Sticky bars have scroll padding set to clear them; not checked by tabbing |
| 2.5.7 Dragging Movements | Supports | Supports | Blocks also move with buttons. The themes have no dragging |
| 2.5.8 Target Size (Minimum) | Supports | Supports | Admin targets are 44 px or more; axe-core checks 24 px everywhere |
| 3.1.2 Language of Parts | Partially supports | Supports | Meets it in English; see known problems for the other languages |
| 3.2.3 Consistent Navigation | Supports | Supports | One shared layout |
| 3.2.4 Consistent Identification | Supports | Supports | Shared components |
| 3.3.3 Error Suggestion | Supports | Supports | Messages say what is expected ("must be at least 3"). The themes have no fields that can be wrong |
| 3.3.4 Error Prevention (Legal, Financial, Data) | Partially supports | Supports | See known problems. The themes store nothing |
| 3.3.8 Accessible Authentication (Minimum) | Supports | Supports | A passkey, a provider or an emailed link. Nothing to remember, and codes can be pasted |
| 4.1.3 Status Messages | Partially supports | Supports | Results of actions use `role="status"` or `role="alert"`; see known problems. The themes' alert and filter load with the page |

## Still to be checked by a person

With a screen reader (NVDA or JAWS on Windows, VoiceOver on macOS and iOS,
TalkBack on Android):

- 1.3.1: admin tables on a phone, where they are laid out as cards.
- 4.1.2: the visual editor and its rich-text fields, the phone menu, tabs,
  dialogs, and the upload progress.
- 4.1.3: that the status messages are read out, also after a page is swapped
  without a full load.

With a keyboard only:

- 2.1.1, 2.1.2 and 2.4.3: each admin page, the visual editor and the
  themes' menu, tabs and dialog.
- 2.4.11: tabbing past the sticky header and the admin's sticky action bar.

By eye:

- 1.4.4 at 200% zoom, 1.4.10 at 320 px, and 1.4.12 with the WCAG text
  spacing.
- 1.4.11: borders, icons and charts.
