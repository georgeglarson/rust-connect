# bash completion for rust-connect
_rust_connect() {
    mapfile -t COMPREPLY < <(
        rust-connect complete -- "${COMP_WORDS[@]:1:COMP_CWORD}" 2>/dev/null | cut -f1
    )
}
# File names where rust-connect has nothing to offer.
complete -o default -F _rust_connect rust-connect
