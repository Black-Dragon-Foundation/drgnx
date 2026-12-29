#!/usr/bin/env zsh
# The fleet's file host (fleet-update.sh): HTTP/1.1 GET of the plain files of one folder, for the jobs that download. It
# is zsh's own TCP module, so the fleet's image needs no web server. It runs in the fleet's closed network only.
#   fleet-files.zsh FOLDER PORT
# It prints LISTENING when it accepts connections, then serves until it is killed.
emulate -L zsh
setopt no_unset
zmodload zsh/net/tcp || exit 2
zmodload -F zsh/stat b:zstat || exit 2
folder=${1:?usage: fleet-files.zsh FOLDER PORT}
port=${2:?usage: fleet-files.zsh FOLDER PORT}

# one request on standard input, its answer on standard output, then the connection ends
answer() {
  local method target version line file
  read -r method target version || return
  # the headers, to the empty line
  while read -r line && [[ -n ${line%$'\r'} ]]; do :; done
  file=${target#/}
  # a plain name of the folder: no path, no hidden file
  if [[ $method != GET || $file != [A-Za-z0-9]* || $file == *[^A-Za-z0-9._-]* || ! -f $folder/$file ]]; then
    print -rn -- $'HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
    return
  fi
  print -rn -- $'HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\nContent-Length: '
  print -rn -- "$(zstat +size -- $folder/$file)"$'\r\n\r\n'
  cat -- $folder/$file
}

ztcp -l $port || exit 1
listener=$REPLY
print LISTENING
while ztcp -a $listener; do
  fd=$REPLY
  ( ztcp -c $listener; answer <&$fd >&$fd ) &!
  ztcp -c $fd
done
