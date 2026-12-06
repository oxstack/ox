#!/bin/sh
printf '%s\n' "$*" >> launches
printf '%s\n' "$@" > args
IFS= read -r row || exit 1
printf '%s\n' "$row" > wire
if [ -f require-sign-in ]; then
  printf '%s\n' 'no Claude subscription sign-in found. Run ox login claude first' >&2
  exit 1
fi
cat initialize.response
while IFS= read -r row; do
  printf '%s\n' "$row" >> wire
  if [ -f disconnect-before-echo ]; then exit 0; fi
done
