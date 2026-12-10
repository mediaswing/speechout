# Common Speech Output

Common Speech Output reads documents and web pages aloud and describes photos.
It is written in Rust, and accessibility is its guiding principle: everything
can be done from the keyboard, and every control can be used with a screen
reader (NVDA, JAWS and Narrator on Windows, VoiceOver on macOS, Orca on Linux).

The program is called `speechout`: that is what to type to start it from a
terminal, and the name of the file that is installed.

## What it does

- **Reads PDF, TXT, DOCX, ODT, PPTX, EPUB, CSV, XLSX and ODS files aloud**, in a voice built into your computer or
  a cloud voice from ElevenLabs, OpenAI TTS, Deepgram Aura or Speechify.
- **Reads web pages aloud**, such as news articles: just the article, without the
  menus, adverts and links around it.
- **Saves the speech as an MP3 file.**
- **Describes JPEG, JPEG XL and HEIF/HEIC photos** using an AI model on your own computer,
  through Ollama or an OpenAI-compatible server such as LM Studio.
- **Says where a geotagged photo was taken**, if you turn this on.
- **Changes how words are spoken** with XML wordlists, to fix pronunciation or
  keep what is read aloud suitable for a classroom.
- **Plays MP3 files and transcribes speech in them**, on your own computer with
  [whisper.cpp](https://github.com/ggml-org/whisper.cpp), naming each voice
  Speaker 1, Speaker 2 and so on.
- **Speaks your language**: the app's buttons and messages are in English or
  Welsh, and you can add other languages with a translation file of your own.

## Installing

Downloads are on the [releases page](https://github.com/mediaswing/speechout/releases).

| System | Download |
| --- | --- |
| Windows on x64 PCs | `speechout-<version>-windows-x86_64.msi` |
| Windows on Arm PCs | `speechout-<version>-windows-aarch64.msi` |
| macOS on Apple Silicon | `speechout-<version>-macos-aarch64.pkg` |
| Ubuntu 22.04 or later on x64 PCs | `speechout-<version>-ubuntu-amd64.deb` |
| Ubuntu 22.04 or later on Arm | `speechout-<version>-ubuntu-arm64.deb` |

The downloads aren't signed with a paid certificate, so your computer may warn
you. On Windows, choose **More info**, then **Run anyway**, then follow the
installer's steps; its last page has a box to open the app. On a Mac the app has an
ad hoc signature: if macOS refuses the package, open **System Settings**, then
**Privacy & Security**, and choose **Open Anyway**.

On Ubuntu, install with `sudo apt install ./speechout-<version>-ubuntu-amd64.deb`
(or the `arm64` one), which also installs the eSpeak NG voices. HEIC photos need
`libheif-examples`, which is recommended and normally installed with it.

## Using it

The window has four tabs down the left side, with the selected tab's controls to
the right. Each control has a line to itself, apart from the four buttons that
control reading, which share one, and a few that sit beside the button that acts
on them, such as **Wordlist to remove** with **Remove this wordlist**. With very
large text, that button goes underneath instead. The status bar at the bottom
says what is happening. Screen readers announce its messages without the focus
moving.

### General

**What to read** chooses between **Read a File**, **Free Text** and
**Web Reader**. With **Read a File**, type the path of a file and press Enter, or
use **Choose a file**. With **Free Text**, type or paste the text into the box
that appears across the pane. With **Web Reader**, type or paste the address of
a web page, such as a news article, and press Enter or use **Open Page**; or just
press **Read Aloud** or **Save as MP3**, which open it first. Only the article is
read, starting with its headline, as a browser's reader view shows it: menus,
adverts and links to other stories are left out. Saved MP3 files are named after
the headline. If the page can't be read (it can't be reached, needs you to
subscribe or sign in, or has no article), a message box says why. Choosing a
file, with Ctrl+O or by dropping one on the window, goes back to **Read a File**
and keeps what you typed and the web page. Then choose a
**Speech Service** and a **Voice**, and use **Read Aloud**, **Pause**, **Stop** or
**Save as MP3**. Cloud services appear once you've saved a key for them.

Text over 4,500 characters is saved as several MP3 files, named like
`speech (part 1 of 3).mp3`. If any of those files already exist, the app asks
before replacing them. To get one file instead, choose **Stitch the parts
together into one file** under **Saving MP3 Files** on the Settings tab.

An EPUB book is saved as one MP3 file for each chapter instead, however long the
chapter is, using the book's table of contents. Saving `Old Man.mp3` writes
`Old Man 01 - Opening pages.mp3`, `Old Man 02 - The Old Man and the Sea.mp3` and so
on. Each file is tagged with the book as its album and the chapter's number as
its track number, so players keep the chapters in order. A heading that has
almost nothing under it, such as "Chapter I." just before "Death Trap.", goes
with the chapter after it. Stitching the parts together saves the whole book as
one file. **Read Aloud** always reads the whole book.

Each MP3 is tagged with the artist "Common Speech Output" and a title made from
its file name, so `my_talk-notes.mp3` is called "My Talk Notes".

A CSV file is read as sentences rather than cell by cell. The reading starts with
how many rows there are and what the columns are called, then each row is one
sentence that names its columns, such as `Transaction ID TXN-0002: date 3 January
2026, description Rent, amount minus 950 pounds and balance 5,150 pounds.` Dates
written as 2026-01-03 are read as dates, and amounts with a currency symbol or a
currency column as pounds and pence, dollars or euros. Something every row shares,
such as the currency, is said once at the start, and empty cells are left out.
Files that use semicolons or tabs between values, as some spreadsheets save them,
work too.

When you choose a photo, the local AI system describes it and the description goes
in the text box, ready to read aloud or save. If Ollama is installed but not running,
the app starts it as soon as you choose a photo and says so in the status bar, and
Ollama keeps running after the app closes. If the chosen model
gives no answer, the app tries your other models that understand images.

### Settings

- **API keys** for the cloud services: choose a **Speech Service**, then type its
  key. Services that already have a key say so in the list. A **Sign up for**
  link under the box opens that service's sign-up page in your web browser.
- **Appearance**: Standard, or High Contrast with white and yellow on black.
- **Language** of the app's buttons and messages. Unless you choose one, it is
  your computer's language if the app has a translation for it, and English if
  not. See [Translations](#translations).
- **Local AI system**, its **address**, and the **image description model**.
- **Say where a geotagged photo was taken**.
- **Folder for debug logs**.

- **Transcribing Audio**: where whisper.cpp is, if it isn't found by itself.
- **Updates**: whether to check for a new version when the app starts, and a
  button to check now. Checking is on unless you turn it off. When there is a new
  version, the status bar says so and this section has a link to download it; one
  found when the app starts is also shown in a dialog that offers to open the
  download page. The app never downloads or installs anything itself.

### Wordlist

Import wordlists, turn each on or off with its checkbox, and remove those you no
longer want. Three examples are installed the first time the app runs:

| Wordlist | Starts | What it does |
| --- | --- | --- |
| UK place names | On | Pronounces names such as Leicester and Bicester |
| Technology terms | On | Pronounces terms such as SQL and JSON |
| Classroom safe | Off | Replaces swear words and slurs with mild alternatives |

The text you see isn't changed, only what is spoken and saved. No word list can be
complete, so check anything important before playing it to a class.

A wordlist is an XML file, up to 5 MB and 50,000 entries, saved as UTF-8:

```xml
<wordlist name="My wordlist" description="What it is for">
  <entry match="Leicester" replace="Lester"/>
  <entry match="SQL" replace="sequel" case-sensitive="true"/>
  <entry match="C#" replace="C sharp"/>
  <entry match="Dr." replace="Doctor" whole-word="false"/>
</wordlist>
```

`match` is plain text, not a pattern. Entries match whole words and ignore case
unless you say otherwise. The longest match wins.

### Audio Player

Choose an MP3, WAV or WMA file, then use **Play**, **Pause** and **Stop**. While the file
opens, the app listens to its waveform to tell whether it is mostly speech. If it is,
it is transcribed, and the transcript appears in the **Transcript** box, with a new
paragraph each time the speaker changes, such as `Speaker 2 (1:05): Thanks for
having me.` Music and other sounds aren't transcribed, and nor are MP3s this app
saved, as you already have their text, but **Transcribe** tries anyway. **Save the transcript** saves it as a text file. Only the first two hours of
a recording are transcribed.

Choose a zip file to play the MP3, WAV and WMA files in it as a playlist, in the order
of their names, with numbers compared as numbers, so `Track 2` comes before `Track 10`.
Play goes from one track to the next, and **Previous** and **Next** (Ctrl+B and
Ctrl+F) move between them. Each track that is speech is transcribed in turn, into one
transcript with each track's name above its text; if none is speech, **Transcribe**
tries them all. Nothing is unzipped to disk, and a track larger than 1 GB must be
unzipped before it can be played.

Transcribing uses whisper.cpp's `whisper-cli` program and its base English model.
**Nothing is installed or downloaded without asking you first**:

- If whisper.cpp isn't installed and you have Homebrew on a Mac, the app asks before
  running `brew install whisper-cpp`. On Ubuntu and Windows there is no installer to
  offer, so get whisper.cpp from [its releases](https://github.com/ggml-org/whisper.cpp/releases)
  or build it, then choose `whisper-cli` on the Settings tab.
- The model, about 148 MB, is downloaded from Hugging Face the first time it is
  needed, after you agree. It is checked against its SHA-256 and kept beside the
  settings database, in a `whisper` folder.

If transcription can't be done, the status bar tells you why, with a certain amount
of attitude.

Speakers are told apart by the pitch and tone of their voices, worked out in the app.
This works well when voices differ clearly, but two similar voices can be taken for
one, and a change of speaker in the middle of a sentence can be missed.

## Keyboard

Press F1 at any time to see this list in the app. "Ctrl" is Cmd (⌘) on a Mac, where
F1 and F2 may need you to hold Fn as well.

| Keys | Action |
| --- | --- |
| Tab, Shift+Tab | Move between controls |
| Space, Enter | Press the control with the focus |
| Ctrl+1, Ctrl+2, Ctrl+3, Ctrl+4 | Go to General, Settings, Wordlist or Audio Player |
| Ctrl+O | Choose a file; on the Audio Player tab, an audio file |
| Ctrl+R | Read aloud; on the Audio Player tab, play |
| Ctrl+P | Pause or resume |
| Ctrl+B, Ctrl+F | On the Audio Player tab, in a playlist, go to the previous or next track |
| Escape | Stop reading, saving, opening, playing or transcribing; close a dropdown list or the keyboard shortcuts |
| Ctrl+S | Save as MP3; on the Settings tab, save the API key; on the Audio Player tab, save the transcript |
| F1 | Show or hide the keyboard shortcuts |
| F2 | Say the status message again |
| Up, Down, Home, End, or a letter | Change the choice in a dropdown |
| Alt+Down (Option+Down on a Mac) | Open a dropdown's list; Alt+Up closes it |
| Ctrl+Plus, Ctrl+Minus, Ctrl+0 | Make everything larger or smaller, or reset it |

## Translations

The app's own words (its buttons, labels, messages and errors) can be in any
language. The text of your documents, what the voices say, and the sentences the
app makes from CSV tables stay as they are.

Welsh (Cymraeg) is built in. It is a first draft that hasn't yet been checked by
a fluent Welsh speaker, so corrections are welcome.

To add a language:

1. On the Settings tab, under **Language**, press **Save a template for a new
   translation**. The template is also in the source, at
   [`assets/translations/template.xml`](assets/translations/template.xml).
2. Set the language code (such as `de` or `pt-BR`) and the language's own name
   at the top, then put each translation in its `<translated>` element. Keep
   every `{placeholder}` as it is; they can move within the sentence.
3. Save the file, with any name ending `.xml`, in the `translations` folder
   beside the settings database (see [Where your data goes](#where-your-data-goes)),
   and choose the language on the Settings tab.

```xml
<translation language="de" name="Deutsch">
  <message>
    <english>Opening {name}.</english>
    <translated>{name} wird geöffnet.</translated>
  </message>
</translation>
```

Anything left untranslated, or whose placeholders don't match the English, stays
in English. A file for a language the app already has, such as `cy`, takes the
place of the built-in translation, which is how to try out corrections.

## Where your data goes

Everything the app remembers, including API keys, is in one SQLite database:

| System | Location |
| --- | --- |
| Windows | `%APPDATA%\CommonSpeech\settings.sqlite3` |
| macOS | `~/Library/Application Support/CommonSpeech/settings.sqlite3` |
| Linux | `~/.config/CommonSpeech/settings.sqlite3` |

**API keys in it aren't encrypted**, so that the database can be moved and read by
other tools. Anyone who can read the file can use them. See [SECURITY.md](SECURITY.md).

| What you do | What leaves your computer |
| --- | --- |
| Read a document with system voices | Nothing |
| Read a document with a cloud voice | The text (with wordlists applied), to that service |
| Describe a photo | Nothing: the photo only goes to the AI system on this computer |
| Read a web page with **Web Reader** | A request for that page to its website, as a browser makes, without cookies |
| Play or transcribe an audio file | Nothing: whisper.cpp runs on this computer |
| Transcribe for the first time, and agree to the download | A request to Hugging Face for the speech recognition model |
| Turn on location lookup and describe a geotagged photo | The photo's coordinates, rounded to about 100 metres, to [OpenStreetMap Nominatim](https://nominatim.org/) |
| Start the app, unless update checks are turned off, or check for updates | A request to GitHub for the latest version number |

The app doesn't send any statistics. Debug logs are in a
`logs` folder beside the database, unless you choose another, and never contain
API keys or the text being read.

## Building

You need [Rust](https://rustup.rs/). On Ubuntu you also need:

```
sudo apt install build-essential pkg-config libasound2-dev libxkbcommon-dev libwayland-dev \
  libgl1-mesa-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev espeak-ng
```

```
cargo build --release
cargo test
```

Some tests need something real, so they only run when asked for:

```
cargo test real_read_aloud -- --ignored                # plays through your speakers
E2E_IMAGE=photo.jpg cargo test real_description -- --ignored --nocapture   # needs Ollama and the internet
E2E_AUDIO=talk.mp3 cargo test real_transcription -- --ignored --nocapture   # needs whisper.cpp and its model
E2E_CSV=table.csv cargo test real_csv -- --ignored --nocapture              # prints how a CSV file is read
E2E_URL=https://example.com/news/story cargo test real_web_page -- --ignored --nocapture   # prints the article read from a page
```

Text the app shows is written in English inside `t("…")`, or
`tf("Opening {name}.", &[("name", &name)])` when it has values to fill in, so it
can be translated. Tests check that the template and the built-in translations
list exactly the texts in the code. After adding or changing any, run
`UPDATE_TRANSLATIONS=1 cargo test i18n` to rewrite the template, then update
`assets/translations/cy.xml`: the test lists what is missing.

On Windows, libheif is built into the app to decode HEIC photos, so building
needs it installed with [vcpkg](https://vcpkg.io/), with `VCPKG_ROOT` and
`VCPKGRS_TRIPLET` set, as [the CI workflow](.github/workflows/ci.yml) shows:

```
vcpkg install "libheif[core,libde265]:x64-windows-static-md"
```


### Layout

| Path | What it is |
| --- | --- |
| `src/ui/` | The window, with one file per tab, and its accessibility tests |
| `src/platform/` | Code that differs by system, one file per system |
| `src/package/` | Release packaging, one file per system |
| `src/speech/` | System and cloud voices |
| `src/document.rs` | Text from PDF, TXT, DOCX, ODT, PPTX, EPUB, CSV, XLSX and ODS |
| `src/table.rs` | CSV tables and spreadsheet sheets as sentences to read aloud |
| `src/id3.rs` | The ID3 tags on saved MP3s, and spotting the app's own |
| `src/vision.rs` | Image descriptions and GPS |
| `src/transcribe/` | Telling speech from music, whisper.cpp, and telling speakers apart |
| `src/wordlist.rs`, `wordlists/` | Wordlists and the examples |
| `src/store.rs` | The SQLite database |
| `src/i18n.rs`, `assets/translations/` | Translations, the built-in Welsh and the template |


### Making a release

Set the version in `Cargo.toml`, add a section to `CHANGELOG.md`, and push a tag
such as `v0.1.0`. [The release workflow](.github/workflows/release.yml) builds the
.msi files, the .pkg and the .deb files, and publishes them. The macOS package is
built and ad hoc signed by `speechout --package-macos`, with no shell code.

## Licence

[MIT](LICENSE).

The sounds in `assets/sounds` are CC0, from Freesound: see
[their credits](assets/sounds/CREDITS.txt).

WMA files are decoded by [karbon-audio-lgpl](https://crates.io/crates/karbon-audio-lgpl),
which is derived from FFmpeg and licensed under the LGPL 2.1 or later. It is built
into the app, and its licence is installed with it: see
[assets/licences/LGPL-2.1.txt](assets/licences/LGPL-2.1.txt), which also says how
to rebuild the app with a modified version of it.
