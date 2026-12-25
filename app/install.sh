#!/usr/bin/env bash
# Untitled Media on this computer: builds the page and the program, adds it to the menu.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
(cd "$here/../frontend" && npm ci --silent && npm run build --silent)
(cd "$here" && cargo build --release --locked)
install -Dm755 "$here/target/release/untitled-media" "$HOME/.local/bin/untitled-media"
install -Dm644 "$here/../frontend/dist/icon.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/untitled-media.svg"
mkdir -p "$HOME/.local/share/applications"
printf '[Desktop Entry]\nType=Application\nName=Untitled Media\nComment=Сохранить видео, звук или картинку по ссылке\nExec=%s\nIcon=untitled-media\nCategories=AudioVideo;Network;\nStartupWMClass=untitled-media\nTerminal=false\n' \
  "$HOME/.local/bin/untitled-media" > "$HOME/.local/share/applications/untitled-media.desktop"
echo "Готово: Untitled Media в меню программ."
