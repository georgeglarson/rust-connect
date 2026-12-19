# Translating Rust Connect

Rust Connect speaks the language of your desktop: popups, the tray, the command
line, the launcher, the file managers' menus and the widget for Plasma. The web
page speaks the one of your browser. What has no translation is in English, and
so are the logs, the error messages with technical details, and the API.

## Use another language

The daemon goes by `LANGUAGE`, `LC_ALL`, `LC_MESSAGES` and `LANG`, as other
programs do. For one language in the command line only:

```
LANGUAGE=de rust-connect devices
```

For the daemon's popups and tray, with another language than your desktop's:
`systemctl --user edit rust-connect` and put `Environment=LANGUAGE=de` below
`[Service]`, then restart it.

## Correct a translation

Each language is one file, `po/<language>.po`, in the format of gettext. Any
editor for it works (Lokalize, Poedit, GNOME's Translation Editor), and so does
a text editor.

Many entries carry the comment "Machine translation": no person has checked
those yet. If you read one and it is right, remove the comment. If it is not,
correct it and remove the comment. One corrected entry is welcome on its own.

Keep these as they are in the English text:

- names in braces such as `{device}`: a device's name or a number is put there.
  You can move them within the sentence.
- `%1` and the like, the same for the widget.
- tags such as `<code>`, and what is between backquotes.
- the menu's search words (`phone;android;…`): the English ones stay, in front,
  so a search in English finds the program too; add your language's after them.
  The list is split by the ASCII `;`, which also ends it. Not your language's own
  semicolon, and not a comma.

Georgian, Icelandic, Interlingue, Irish, Malayalam, Sanskrit and West Frisian
have only what people had translated for KDE Connect and GSConnect. What a machine
made of the rest was too often wrong, so it is in English: these need you most.

The head of each file names the people whose translations were taken over, as far
as KDE Connect's and GSConnect's files name them.

There are no plural forms. A count can be any number, so word the sentence to fit
all of them, such as "Files: {count}".

## Add a language

Copy `po/rust-connect.pot` to `po/<language>.po`, put `"Language: <language>\n"`
in its head, and translate what you like. Then:

```
UPDATE_TEXTS=1 cargo test --all-features --test translations
```

That lists the language in `po/LINGUAS`, and says which entries do not fit their
English text. To see it: `cargo build`, then start the program with `LANGUAGE`.

Entries marked "Machine translation" are also checked for what a machine leaves
half done: dots or a question the English does not have, letters of another
script. For that the test has to know the scripts your language is written in:
a language not written in Latin letters goes in `own_scripts` in
`tests/translations.rs`, and a name it keeps in Latin letters (such as KDE) in
`names` there. A script the test does not know at all is first added to
`script`. The test's message says so too.

## When you change a text in the source

The English text is the key. After adding or changing one, run the command above:
it writes `po/rust-connect.pot` anew. Translations of a text that is gone have to
be removed or moved to the new one; the test names them.

| Where | How a text is marked |
| --- | --- |
| Rust | `tr!("Sent to {name}", name)`, or `text!("...")` for one that is translated later, with `l10n::text` |
| The page's script | `tr('Sent to {name}', { name })` |
| The page's HTML | every text is, except in `<code>` and below `translate="no"`; `data-tr` takes a paragraph with its tags as one |
| The command line's help | every text of it is |
| The widget | `i18n("Sent to %1", name)` |
| The file managers' menu | `_("Send to {device}")` |

The page at `/docs` is in English, as is the description of the API that it shows.

Write whole sentences, not pieces that are put together: the order of the words
differs between languages.
