#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes the media fixtures for tests/media.rs (FR-31) with ffmpeg:
# 0.5 s at 44.1 kHz, stereo, left = 0.5 * sin(2 pi 440 t),
# right = 0.25 * sin(2 pi 1000 t); and the same left channel as a
# 48 kHz mono WAV (no resampling needed). The tests compare the decoded,
# resampled output with these formulas.
#
# Run from this folder: sh make_fixtures.sh   (FFMPEG=/path/to/ffmpeg to override)
set -eu
FF="${FFMPEG:-ffmpeg}"
SRC="aevalsrc=0.5*sin(2*PI*440*t)|0.25*sin(2*PI*1000*t):s=44100:d=0.5"
gen() { "$FF" -hide_banner -loglevel error -y -f lavfi -i "$SRC" "$@"; }
gen -c:a pcm_s16le tone.wav
gen -c:a pcm_s24be tone.aiff
gen -c:a flac tone.flac
gen -c:a libmp3lame -b:a 192k tone.mp3
gen -c:a libvorbis -q:a 6 tone.ogg
gen -c:a aac -b:a 192k tone.m4a
"$FF" -hide_banner -loglevel error -y -f lavfi \
  -i "aevalsrc=0.5*sin(2*PI*440*t):s=48000:d=0.5" -c:a pcm_f32le tone48-mono.wav
ls -l
