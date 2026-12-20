# Command line

Without a command, `rust-connect` is the daemon. With one, it talks to the daemon
that runs. `rust-connect <command> --help` has every option.

A `<device-id>` is the device's name, its id, or the start of its id. In a name
with a space, quote it.

## The daemon

```
rust-connect                    # Daemon with REST API (port 9090)
rust-connect --no-api           # Daemon without the REST API
rust-connect --version          # Version, git commit, and -dirty if it had changes
rust-connect --help             # Full options
```

## Commands

```
rust-connect status             # Daemon health, device count, and a newer version
rust-connect devices            # Table: ID, name, type, state, paired at
                                # for scripts: --available, --ids, --names
rust-connect id                 # This computer's own id
rust-connect search             # Announce this computer again
rust-connect found              # Stop this computer ringing for a device
rust-connect check-for-updates  # Ask GitHub now whether there is a newer version
rust-connect computer           # Its name, type, id, and who can find it
                                # --name "Desk", --visible on|off,
                                # --add-address / --remove-address: also
                                # announce it there (VPN, no broadcasts),
                                # --tray, --shortcuts, --lan, --bluetooth, --browser,
                                # --update-check on|off: say when there is a new one,
                                # --alert: what tells you of a call, a text, ...
rust-connect pair <device-id>   # Outgoing: shows the SAS, waits for the phone.
                                # Incoming request pending: shows the SAS and
                                # asks before accepting (--yes to skip the prompt).
                                # --cancel rejects it, or takes back your own.
rust-connect encryption <device-id>  # The key and both certificate fingerprints
rust-connect unpair <device-id>
rust-connect ping <device-id> ["message"]
rust-connect ring <device-id>   # Make the phone ring so it can be found
rust-connect plugins <device-id>  # NAME  ON/OFF  SOURCE rows
rust-connect plugin <device-id> <name> on|off
                                # prints the updated row
rust-connect settings <device-id> # show them; `--help` lists what can be changed
rust-connect notify-apps <device-id> [app]   # Whose notifications it gets; --send, --except
rust-connect commands <device-id> [add|remove]   # What it can run here; add --key <key> changes one
rust-connect share <device-id> <file or link>... [--open]
rust-connect share <device-id> --text "text"
rust-connect lock <device-id>   # Another computer; or: unlock
rust-connect monitor <device-id> # Another computer, as an extra monitor; --stop
rust-connect battery <device-id>
rust-connect signal <device-id> # Of each SIM
rust-connect calls <device-id>  # Those since it connected; --mute stops it ringing
rust-connect contacts <device-id> [part of a name or number]
rust-connect notifications <device-id>     # With what each can be answered with
rust-connect notifications <device-id> reply <id> "text"   # or: press <id> <button>, dismiss <id>
rust-connect notify <device-id> "title" ["text"] [--app name]
rust-connect run <device-id> [command]     # The commands it offers, or run one; --edit
rust-connect type <device-id> "text"       # "-" reads standard input; --key enter,
                                # with --ctrl, --alt, --shift, --super
rust-connect media <device-id> [play-pause|next|...]  # What plays there;
                                # --player, --seek, --position, --volume, --repeat, --shuffle
rust-connect volume <device-id> [0-100]    # Another computer's outputs; --output, --mute, --use
rust-connect messages <device-id>          # A phone's conversations, each with its <conversation> number
rust-connect messages <device-id> show <conversation> [--last 20]
rust-connect messages <device-id> send (--to <number>... | --conversation <conversation>) ["text"] [--file <path>]... [--sim <id>]
rust-connect messages <device-id> save <file> <path>   # A picture or file, as `show` lists it
rust-connect transfers [--cancel <number>]
rust-connect browse <device-id> [folder]   # The device's files, in the file manager
rust-connect mount <device-id>             # The same, and say where they are
rust-connect unmount <device-id>
rust-connect clipboard [get]    # Print clipboard (or: clipboard set "text")
rust-connect clipboard send <device-id> ["text"]   # What is copied here, or this text
rust-connect clipboard take <device-id>    # Put what it sent last on the clipboard
rust-connect open [file or link...]        # What the desktop starts; see desktop.md
                                # --device <device-id>: to that one, without asking
rust-connect report start       # Keep a detailed log; `report save` writes it to a file
rust-connect completion bash    # Or zsh, fish
```

`--json` prints the daemon's answer as it is, for scripts.

## Which daemon, and which key

The address is `http://127.0.0.1:9090` and the key is read from `api_key` in the
data directory (`~/.local/share/rust-connect`), unless `config.toml` (or the `--config`
file) sets them, `RUST_CONNECT_API_URL` and `RUST_CONNECT_API_KEY` do, or
`--api-url` and `--api-key`. Each in this list wins over those before it.

A key passed as `--api-key` lands in `/proc/<pid>/cmdline`, which any
local user can read, and in your shell history. The key file is the
default for that reason; `RUST_CONNECT_API_KEY` is the next best option.
Reserve the flag for throwaway keys and interactive debugging.

## Completion

Completion in bash, zsh and fish comes with the package and the install
script. Otherwise `rust-connect completion bash` (or `zsh`, `fish`) prints it.
In zsh after the install script, put `~/.local/share/zsh/site-functions` in
`fpath` before `compinit`.

## Exit codes

- `0` success
- `1` the daemon answered with an error, or a local problem: a missing
  API key, an unreadable file, or a device argument that is empty,
  matches no device, or matches more than one
- `2` the daemon could not be reached, or the command line did not parse
  (an unknown command, or `on|off` given anything else)
