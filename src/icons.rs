//! Embedded sapphire gem tray icons (ARGB32 for StatusNotifierItem).

use std::sync::LazyLock;

use ksni::Icon;

const GEM_ON_32: &[u8] = include_bytes!("../assets/gem-on-32.png");
const GEM_OFF_32: &[u8] = include_bytes!("../assets/gem-off-32.png");
const GEM_ON_64: &[u8] = include_bytes!("../assets/gem-on-64.png");
const GEM_OFF_64: &[u8] = include_bytes!("../assets/gem-off-64.png");

fn png_to_argb_icon(png: &[u8]) -> Icon {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("valid gem png");
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("decode gem png");
    let width = info.width as i32;
    let height = info.height as i32;

    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.buffer_size() / 3) * 4);
            for chunk in buf[..info.buffer_size()].chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        other => panic!("unexpected png color type: {other:?}"),
    };

    let mut data = rgba;
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1); // RGBA → ARGB
    }

    Icon {
        width,
        height,
        data,
    }
}

fn load_pair(png_32: &[u8], png_64: &[u8]) -> Vec<Icon> {
    vec![png_to_argb_icon(png_32), png_to_argb_icon(png_64)]
}

static ICONS_ON: LazyLock<Vec<Icon>> = LazyLock::new(|| load_pair(GEM_ON_32, GEM_ON_64));
static ICONS_OFF: LazyLock<Vec<Icon>> = LazyLock::new(|| load_pair(GEM_OFF_32, GEM_OFF_64));

pub fn icons_for(active: bool) -> Vec<Icon> {
    if active {
        ICONS_ON.clone()
    } else {
        ICONS_OFF.clone()
    }
}
