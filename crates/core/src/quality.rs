//! Video quality of a file: read from the file itself with `ffprobe` when it is
//! installed (part of ffmpeg, which mpv already pulls in), with the release name
//! ("1080p.BluRay.x265.DTS-HD.MA.5.1") filling in what probing can't tell
//! (the source) or everything, if ffprobe isn't there.

use std::path::Path;
use std::process::{Command, Stdio};

/// Stream facts from ffprobe, stored per file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaInfo {
    /// Video width in pixels.
    pub width: Option<u32>,
    /// Video height in pixels.
    pub height: Option<u32>,
    /// ffprobe codec name: "hevc", "h264", "av1"…
    pub video_codec: Option<String>,
    /// "Dolby Vision", "HDR10", "HLG"; None = SDR.
    pub hdr: Option<String>,
    /// ffprobe codec name, or its profile when that says more ("DTS-HD MA").
    pub audio_codec: Option<String>,
    /// Audio channel count of the default track.
    pub audio_channels: Option<u32>,
}

/// What the movie page shows, e.g. `4K · Dolby Vision · HEVC · Blu-ray Remux · TrueHD Atmos 7.1`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Quality {
    /// "4K", "1080p", "720p" or "SD (w×h)".
    pub resolution: Option<String>,
    /// "Dolby Vision", "HDR10", "HDR10+", "HLG"; None = SDR.
    pub hdr: Option<String>,
    /// Video codec ("HEVC").
    pub video: Option<String>,
    /// Release source ("Blu-ray Remux", "WEB-DL").
    pub source: Option<String>,
    /// Audio codec, Atmos and channels ("TrueHD Atmos 7.1").
    pub audio: Option<String>,
}

impl Quality {
    /// All parts " · "-joined, e.g. "4K · HDR10 · HEVC · Blu-ray · DTS-HD MA 5.1".
    pub fn summary(&self) -> String {
        [&self.resolution, &self.hdr, &self.video, &self.source, &self.audio]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Nothing known at all.
    pub fn is_empty(&self) -> bool {
        self.summary().is_empty()
    }
}

/// Probe facts first, the release name for the rest.
pub fn describe(path: &str, media: Option<&MediaInfo>) -> Quality {
    let name = from_name(path);
    let Some(m) = media else { return name };
    let name_atmos = name.audio.as_deref().is_some_and(|a| a.contains("Atmos"));
    let probed_audio = m.audio_codec.as_deref().map(|c| {
        let mut a = audio_name(c);
        // The name knows about Atmos when the probe doesn't.
        if name_atmos && !a.contains("Atmos") {
            a.push_str(" Atmos");
        }
        if let Some(ch) = m.audio_channels {
            a = format!("{a} {}", channels(ch));
        }
        a
    });
    Quality {
        resolution: m.width.zip(m.height).map(|(w, h)| resolution(w, h)).or(name.resolution),
        hdr: m.hdr.clone().or(if m.video_codec.is_some() { None } else { name.hdr }),
        video: m.video_codec.as_deref().map(video_name).or(name.video),
        source: name.source,
        audio: probed_audio.or(name.audio),
    }
}

fn resolution(w: u32, h: u32) -> String {
    // By width first: a 2.39:1 "1080p" film is 1920×800.
    if w >= 3200 || h >= 2000 {
        "4K".into()
    } else if w >= 1800 || h >= 1000 {
        "1080p".into()
    } else if w >= 1200 || h >= 700 {
        "720p".into()
    } else {
        format!("SD ({w}×{h})")
    }
}

fn video_name(codec: &str) -> String {
    match codec {
        "hevc" => "HEVC".into(),
        "h264" => "H.264".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "mpeg4" => "MPEG-4".into(),
        "mpeg2video" => "MPEG-2".into(),
        "vc1" => "VC-1".into(),
        other => other.to_uppercase(),
    }
}

fn audio_name(codec: &str) -> String {
    match codec {
        "truehd" => "TrueHD".into(),
        "eac3" => "Dolby Digital Plus".into(),
        "ac3" => "Dolby Digital".into(),
        "dts" => "DTS".into(),
        "aac" => "AAC".into(),
        "flac" => "FLAC".into(),
        "opus" => "Opus".into(),
        "mp3" => "MP3".into(),
        "vorbis" => "Vorbis".into(),
        c if c.starts_with("pcm") => "PCM".into(),
        other => other.to_owned(), // already a profile, e.g. "DTS-HD MA"
    }
}

fn channels(n: u32) -> String {
    match n {
        1 => "Mono".into(),
        2 => "2.0".into(),
        3 => "2.1".into(),
        6 => "5.1".into(),
        7 => "6.1".into(),
        8 => "7.1".into(),
        n => format!("{n}ch"),
    }
}

/// Everything the release name says.
pub fn from_name(path: &str) -> Quality {
    let file = Path::new(path).file_name().and_then(|f| f.to_str()).unwrap_or(path);
    let lower = file.to_lowercase();
    let tokens: Vec<&str> =
        lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '+').filter(|t| !t.is_empty()).collect();
    let has = |t: &str| tokens.contains(&t);
    let joined = format!(" {} ", tokens.join(" "));
    let seq = |s: &str| joined.contains(&format!(" {s} "));

    let resolution = if has("2160p") || has("4k") || has("uhd") {
        Some("4K")
    } else if has("1080p") || has("1080i") {
        Some("1080p")
    } else if has("720p") {
        Some("720p")
    } else if has("576p") || has("480p") {
        Some("SD")
    } else {
        None
    };
    let hdr = if has("dv") || has("dovi") || seq("dolby vision") {
        Some("Dolby Vision")
    } else if has("hdr10+") || has("hdr10plus") {
        Some("HDR10+")
    } else if has("hdr") || has("hdr10") {
        Some("HDR10")
    } else if has("hlg") {
        Some("HLG")
    } else {
        None
    };
    let video = if has("x265") || has("h265") || has("hevc") || seq("h 265") {
        Some("HEVC")
    } else if has("x264") || has("h264") || has("avc") || seq("h 264") {
        Some("H.264")
    } else if has("av1") {
        Some("AV1")
    } else if has("xvid") || has("divx") {
        Some("MPEG-4")
    } else {
        None
    };
    let remux = has("remux");
    let source = if (has("bluray") || seq("blu ray") || has("bdremux") || has("bdrip") || has("brrip")) && remux
        || has("bdremux")
    {
        Some("Blu-ray Remux")
    } else if has("bluray") || seq("blu ray") || has("bdrip") || has("brrip") || has("bd") {
        Some("Blu-ray")
    } else if remux {
        Some("Remux")
    } else if has("webdl") || seq("web dl") {
        Some("WEB-DL")
    } else if has("webrip") || seq("web rip") {
        Some("WEBRip")
    } else if has("web") {
        Some("WEB")
    } else if has("hdtv") {
        Some("HDTV")
    } else if has("dvdrip") || has("dvd") || has("dvd5") || has("dvd9") {
        Some("DVD")
    } else if has("hdrip") {
        Some("HDRip")
    } else {
        None
    };
    let codec = if has("truehd") {
        Some("TrueHD")
    } else if seq("dts hd ma") || has("dtshd") || seq("dts hd") {
        Some("DTS-HD MA")
    } else if has("dts") {
        Some("DTS")
    } else if has("ddp") || has("eac3") || has("dd+") || tokens.iter().any(|t| t.starts_with("ddp")) {
        Some("Dolby Digital Plus")
    } else if has("ac3") || has("dd") || tokens.iter().any(|t| t.starts_with("dd5")) {
        Some("Dolby Digital")
    } else if has("aac") || tokens.iter().any(|t| t.starts_with("aac")) {
        Some("AAC")
    } else if has("flac") {
        Some("FLAC")
    } else if has("opus") {
        Some("Opus")
    } else {
        None
    };
    let ch = ["7 1", "5 1", "2 0"]
        .iter()
        .find(|c| joined.contains(&format!("{c} ")) || joined.contains(&format!("{} ", c.replace(' ', ""))));
    let audio = codec.map(|c| {
        let mut a = c.to_owned();
        if has("atmos") {
            a.push_str(" Atmos");
        }
        if let Some(ch) = ch {
            a = format!("{a} {}", ch.replace(' ', "."));
        }
        a
    });
    Quality {
        resolution: resolution.map(Into::into),
        hdr: hdr.map(Into::into),
        video: video.map(Into::into),
        source: source.map(Into::into),
        audio,
    }
}

/// Run ffprobe on one file. `None` if ffprobe isn't installed (try again once it
/// is); an empty `MediaInfo` if it couldn't read the file (don't keep trying).
pub fn probe(path: &Path) -> Option<MediaInfo> {
    let out = match Command::new("ffprobe")
        .args(["-v", "error", "-show_entries"])
        .arg("stream=codec_type,codec_name,profile,width,height,channels,color_transfer:stream_side_data=side_data_type:stream_disposition=attached_pic,default")
        .args(["-of", "default=nw=0"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(out) => out,
        Err(_) => return None, // not installed
    };
    if !out.status.success() {
        return Some(MediaInfo::default());
    }
    Some(parse_ffprobe(&String::from_utf8_lossy(&out.stdout)))
}

/// ffprobe's `default` writer: `[STREAM]` blocks of `key=value` lines, side data
/// in nested `[SIDE_DATA]` blocks and dispositions as `DISPOSITION:key=value`.
fn parse_ffprobe(text: &str) -> MediaInfo {
    #[derive(Default)]
    struct Stream {
        kind: String,
        codec: String,
        profile: String,
        width: Option<u32>,
        height: Option<u32>,
        channels: Option<u32>,
        transfer: String,
        dovi: bool,
        cover: bool,
        default: bool,
    }
    let mut streams: Vec<Stream> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "[STREAM]" {
            streams.push(Stream::default());
            continue;
        }
        let (Some(s), Some((k, v))) = (streams.last_mut(), line.split_once('=')) else { continue };
        match k {
            "codec_type" => s.kind = v.into(),
            "codec_name" => s.codec = v.into(),
            "profile" => s.profile = v.into(),
            "width" => s.width = v.parse().ok().filter(|&w| w > 0),
            "height" => s.height = v.parse().ok().filter(|&h| h > 0),
            "channels" => s.channels = v.parse().ok().filter(|&c| c > 0),
            "color_transfer" => s.transfer = v.into(),
            "side_data_type" if v.contains("DOVI") => s.dovi = true,
            "DISPOSITION:attached_pic" => s.cover = v == "1",
            "DISPOSITION:default" => s.default = v == "1",
            _ => {}
        }
    }
    let mut info = MediaInfo::default();
    if let Some(v) = streams.iter().find(|s| s.kind == "video" && !s.cover && s.width.is_some()) {
        info.width = v.width;
        info.height = v.height;
        info.video_codec = Some(v.codec.clone()).filter(|c| !c.is_empty());
        info.hdr = if v.dovi {
            Some("Dolby Vision".into())
        } else {
            match v.transfer.as_str() {
                "smpte2084" => Some("HDR10".into()),
                "arib-std-b67" => Some("HLG".into()),
                _ => None,
            }
        };
    }
    let audio = streams.iter().filter(|s| s.kind == "audio");
    let a = audio.clone().find(|s| s.default).or_else(|| audio.clone().next());
    if let Some(a) = a {
        let p = a.profile.as_str();
        info.audio_codec = Some(if p.starts_with("DTS-HD") || p.starts_with("DTS:X") || p.contains("Atmos") {
            p.replace("Dolby Digital Plus + Dolby Atmos", "Dolby Digital Plus Atmos")
                .replace("Dolby TrueHD + Dolby Atmos", "TrueHD Atmos")
        } else {
            a.codec.clone()
        })
        .filter(|c| !c.is_empty());
        info.audio_channels = a.channels;
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names() {
        let q = from_name("/m/Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR.HEVC.TrueHD.Atmos.7.1-FGT.mkv");
        assert_eq!(q.summary(), "4K · Dolby Vision · HEVC · Blu-ray Remux · TrueHD Atmos 7.1");
        let q = from_name("Heat (1995) 1080p BluRay x265 10bit DTS-HD MA 5.1.mkv");
        assert_eq!(q.summary(), "1080p · HEVC · Blu-ray · DTS-HD MA 5.1");
        let q = from_name("Movie.2020.1080p.AMZN.WEB-DL.DDP5.1.H.264-GRP.mkv");
        assert_eq!(q.summary(), "1080p · H.264 · WEB-DL · Dolby Digital Plus 5.1");
        assert!(from_name("Alien (1979).mkv").is_empty());
    }

    #[test]
    fn ffprobe_output() {
        let text = "[STREAM]\ncodec_name=hevc\nprofile=Main 10\ncodec_type=video\nwidth=3840\nheight=1600\n\
                    color_transfer=smpte2084\nDISPOSITION:default=1\nDISPOSITION:attached_pic=0\n\
                    [SIDE_DATA]\nside_data_type=DOVI configuration record\n[/SIDE_DATA]\n[/STREAM]\n\
                    [STREAM]\ncodec_name=truehd\nprofile=Dolby TrueHD + Dolby Atmos\ncodec_type=audio\nchannels=8\n\
                    DISPOSITION:default=1\nDISPOSITION:attached_pic=0\n[/STREAM]\n\
                    [STREAM]\ncodec_name=mjpeg\ncodec_type=video\nwidth=600\nheight=900\nDISPOSITION:attached_pic=1\n[/STREAM]\n";
        let m = parse_ffprobe(text);
        assert_eq!((m.width, m.height), (Some(3840), Some(1600)));
        assert_eq!(m.hdr.as_deref(), Some("Dolby Vision"));
        let q = describe("x.mkv", Some(&m));
        assert_eq!(q.summary(), "4K · Dolby Vision · HEVC · TrueHD Atmos 7.1");

        // Probe wins on resolution; the name still supplies the source.
        let m = MediaInfo {
            width: Some(1920),
            height: Some(800),
            video_codec: Some("h264".into()),
            audio_codec: Some("ac3".into()),
            audio_channels: Some(6),
            ..Default::default()
        };
        assert_eq!(describe("Film.720p.BluRay.mkv", Some(&m)).summary(), "1080p · H.264 · Blu-ray · Dolby Digital 5.1");
    }
}
