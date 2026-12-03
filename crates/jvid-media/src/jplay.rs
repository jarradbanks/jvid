//! Optional jclip metadata: https://github.com/jarradbanks/jclip/blob/main/docs/sidecar.md.

use std::io::ErrorKind;
use std::path::Path;

use jvid_core::model::{ProbeInfo, SourceMarker, StreamInfo};
use jvid_core::time::{FLICKS_PER_SECOND, Time};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default)]
struct Sidecar {
    version: u32,
    audio_tracks: Vec<String>,
    markers: Vec<Marker>,
}

impl Default for Sidecar {
    fn default() -> Self {
        Self {
            version: 1,
            audio_tracks: Vec::new(),
            markers: Vec::new(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Marker {
    t: u64,
    kind: String,
    label: String,
}

fn read_sidecar(media: &Path) -> Option<Sidecar> {
    let parent = media.parent()?;
    let name = Path::new(media.file_name()?);
    let paths = [
        parent
            .join(".jclip/metadata")
            .join(name.with_added_extension("jclip.json")),
        parent
            .join(".jplay/metadata")
            .join(name.with_added_extension("jplay.json")),
        media.with_extension("jplay.json"),
    ];
    for path in paths {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                tracing::warn!(path = %path.display(), "could not read jclip sidecar: {e}");
                return None;
            }
        };
        let sidecar = serde_json::from_slice(&bytes).inspect_err(|e| {
            tracing::warn!(path = %path.display(), "invalid jclip sidecar: {e}");
        });
        return sidecar.ok();
    }
    None
}

pub(crate) fn import(media: &Path, info: &mut ProbeInfo) {
    let Some(sidecar) = read_sidecar(media) else {
        return;
    };
    if sidecar.version > 1 {
        tracing::warn!(
            version = sidecar.version,
            "newer jclip sidecar version; reading known fields"
        );
    }
    let audio = info.streams.iter_mut().filter_map(|s| match s {
        StreamInfo::Audio(a) => Some(a),
        _ => None,
    });
    for (audio, name) in audio.zip(sidecar.audio_tracks) {
        if !name.trim().is_empty() {
            audio.title = Some(name);
        }
    }
    info.markers = sidecar
        .markers
        .into_iter()
        .filter_map(|m| {
            let flicks = m.t.checked_mul((FLICKS_PER_SECOND / 1000) as u64)?;
            let time = Time(i64::try_from(flicks).ok()?);
            if time >= info.duration {
                return None;
            }
            let name = if m.label.is_empty() {
                m.kind
                    .split('_')
                    .map(|word| {
                        let mut chars = word.chars();
                        match chars.next() {
                            Some(first) => {
                                first.to_uppercase().collect::<String>() + chars.as_str()
                            }
                            None => String::new(),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                m.label
            };
            Some(SourceMarker { time, name })
        })
        .collect();
    info.markers.sort_by_key(|m| m.time);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_filename_sidecars_keep_same_stem_clips_separate() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join(".jclip/metadata");
        let previous = dir.path().join(".jplay/metadata");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::create_dir_all(&previous).unwrap();
        let video = dir.path().join("moment.mp4");
        let image = dir.path().join("moment.png");
        std::fs::write(
            current.join("moment.png.jclip.json"),
            r#"{"markers":[{"label":"Image"}]}"#,
        )
        .unwrap();
        std::fs::write(
            previous.join("moment.mp4.jplay.json"),
            r#"{"markers":[{"label":"Video"}]}"#,
        )
        .unwrap();
        assert_eq!(read_sidecar(&image).unwrap().markers[0].label, "Image");
        assert_eq!(read_sidecar(&video).unwrap().markers[0].label, "Video");

        std::fs::write(current.join("moment.mp4.jclip.json"), "{").unwrap();
        assert!(
            read_sidecar(&video).is_none(),
            "invalid current metadata takes precedence"
        );
    }

    #[test]
    fn missing_invalid_and_forward_compatible_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("my.clip.mp4");
        let path = media.with_extension("jplay.json");
        let original = ProbeInfo {
            duration: Time(FLICKS_PER_SECOND),
            ..Default::default()
        };
        for bytes in [None, Some("{"), Some(r#"{"markers":[{"t":-1}]}"#)] {
            if let Some(bytes) = bytes {
                std::fs::write(&path, bytes).unwrap();
            }
            let mut info = original.clone();
            import(&media, &mut info);
            assert_eq!(info, original);
        }
        std::fs::write(
            &path,
            r#"{
            "version":2,"kind":"future","extra":true,
            "markers":[
                {"t":1,"kind":"future_kind","extra":true},
                {},
                {"t":18446744073709551615},
                {"t":13071520000000},
                {"t":1000}
            ]
        }"#,
        )
        .unwrap();
        let mut info = original.clone();
        import(&media, &mut info);
        assert_eq!(
            info.markers,
            [
                SourceMarker {
                    time: Time(0),
                    name: String::new()
                },
                SourceMarker {
                    time: Time(705_600),
                    name: "Future Kind".into()
                },
            ]
        );
        std::fs::write(path, "{}").unwrap();
        let mut info = original.clone();
        import(&media, &mut info);
        assert_eq!(info, original, "missing version and fields default");
    }
}
