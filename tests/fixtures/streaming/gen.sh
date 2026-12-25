#!/bin/sh
# Regenerates the fixtures in this directory with ffmpeg and ffprobe
# (provenance of the files; the tests read them as they are committed).
# Each `*.packets` file is what `ffprobe -show_packets` reports for the
# file (or for the init segment followed by its media segments).
set -e
cd "$(dirname "$0")"
V="-f lavfi -i testsrc2=s=32x32:r=25:d=0.48"
V2="-f lavfi -i testsrc2=s=48x32:r=25:d=0.48"
A="-f lavfi -i sine=f=440:d=0.48:r=48000"
X="-v error -y -bitexact"
H264="-c:v libx264 -preset ultrafast -bf 2 -g 4 -pix_fmt yuv420p"
packets() {
  ffprobe -v error -show_packets -show_data_hash adler32 \
    -show_entries packet=stream_index,pts,dts,duration,size,flags,data_hash \
    -of csv=p=0 "$1" > "$2"
}
# CMAF-style: empty moov, default-base-is-moof, B-frames, two tracks a
# fragment.
ffmpeg $X $V $A $H264 -c:a aac -b:a 16k \
  -movflags frag_keyframe+empty_moov+default_base_moof cmaf-h264-aac.mp4
# Signed composition offsets in version-1 runs, no edit list.
ffmpeg $X $V $H264 \
  -movflags frag_keyframe+empty_moov+default_base_moof+negative_cts_offsets negative-cts-h264.mp4
# Absolute base_data_offset in every tfhd, edit list for the B-frame delay.
ffmpeg $X $V $A $H264 -c:a aac -b:a 16k \
  -movflags frag_keyframe+empty_moov abs-h264-aac.mp4
# The first fragment's samples in the moov's own tables.
ffmpeg $X $V $A $H264 -c:a aac -b:a 16k \
  -movflags frag_keyframe moov-samples-h264-aac.mp4
# HEVC, with a sidx per fragment.
ffmpeg $X $V -c:v libx265 -preset ultrafast -x265-params log-level=none:keyint=4:bframes=1 \
  -pix_fmt yuv420p -tag:v hvc1 -movflags frag_keyframe+empty_moov+default_base_moof+dash hevc.mp4
# Opus, a fragment every 0.1 s.
ffmpeg $X $A -c:a libopus -b:a 16k -frag_duration 100000 \
  -movflags empty_moov+default_base_moof opus.mp4
# DASH: an init segment and media segments per rendition — video at two
# sizes and audio, each a single-track presentation.
ffmpeg $X $V $V2 $A -map 0:v -map 1:v -map 2:a $H264 -c:a aac -b:a 16k \
  -seg_duration 0.16 -use_template 1 -use_timeline 0 \
  -init_seg_name 'dash-$RepresentationID$-init.m4s' \
  -media_seg_name 'dash-$RepresentationID$-$Number$.m4s' -f dash dash.mpd
rm -f dash.mpd
for f in cmaf-h264-aac negative-cts-h264 abs-h264-aac moov-samples-h264-aac hevc opus; do
  packets $f.mp4 $f.packets
done
for r in 0 1 2; do
  cat dash-$r-init.m4s dash-$r-[0-9]*.m4s > joined.mp4
  packets joined.mp4 dash-$r.packets
  rm joined.mp4
done
