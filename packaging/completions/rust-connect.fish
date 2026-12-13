# fish completion for rust-connect
function __rust_connect_offers
    set -l words (commandline -opc) (commandline -ct)
    set -l offers (rust-connect complete -- $words[2..] 2>/dev/null)
    if test -n "$offers"
        printf '%s\n' $offers
    else
        __fish_complete_path (commandline -ct)
    end
end
complete -c rust-connect -f -a '(__rust_connect_offers)'
