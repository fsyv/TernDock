use std::{
    io::Cursor,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use image::{ImageDecoder, ImageFormat, ImageReader, Limits, codecs::png::PngDecoder};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    sync::mpsc,
};
use vnc_core::{
    apple::wire as apple,
    encodings::{DecoderState, decode_rect},
    proto::{
        handshake::check_framebuffer_size,
        messages::{self as rfb, CutTextPayload},
        pseudo::{self, PseudoRect},
    },
    types::{CursorShape, DecodedRect, PixelFormat, Rect, RectPayload, encoding as enc},
};

use super::super::display;

pub(super) const XVP: i32 = -309;
const VMWARE_STATE: i32 = 0x574d5665;
const VMWARE_POSITION: i32 = 0x574d5666;

pub(super) enum Event {
    Rect(DecodedRect),
    Pseudo(PseudoRect),
    Frame,
    Clipboard(CutTextPayload),
    Bell,
    Fence(u32, Vec<u8>),
    EndContinuous,
    Power { version: u8, code: u8 },
    End(Result<(), String>),
}

pub(super) async fn read(
    mut stream: impl AsyncRead + Unpin + Send,
    pixel: PixelFormat,
    mut width: u16,
    mut height: u16,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let reader = &mut stream;
    let mut decoder = DecoderState::new(pixel);
    loop {
        let kind = match reader.read_u8().await {
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            result => result.map_err(display)?,
        };
        let event = match kind {
            0 => {
                let count = rfb::read_framebuffer_update_header(reader)
                    .await
                    .map_err(display)?;
                for _ in 0..count {
                    let (rect, encoding) = rfb::read_rect_header(reader).await.map_err(display)?;
                    let event = match encoding {
                        enc::PSEUDO_LAST_RECT => break,
                        XVP | VMWARE_POSITION => continue,
                        VMWARE_STATE => {
                            reader.read_u16().await.map_err(display)?;
                            continue;
                        }
                        enc::PSEUDO_VMWARE_CURSOR => {
                            Event::Pseudo(PseudoRect::Cursor(vmware_cursor(reader, rect).await?))
                        }
                        apple::encoding::DISPLAY_LAYOUT => {
                            // Apple monitor metadata is advisory. Once a complete
                            // length-delimited record was read, an unknown format
                            // must not tear down the desktop or discard valid EDS.
                            let body = apple::read_u16_prefixed(reader, "display layout")
                                .await
                                .map_err(display)?;
                            let Ok(layout) = apple::parse_display_layout(&body) else {
                                continue;
                            };
                            Event::Pseudo(PseudoRect::AppleLayout(layout))
                        }
                        kind if pseudo::is_pseudo(kind) => {
                            let value =
                                pseudo::read_pseudo_rect(reader, rect, kind, &pixel, &mut decoder)
                                    .await
                                    .map_err(display)?;
                            match &value {
                                PseudoRect::DesktopSize {
                                    width: w,
                                    height: h,
                                }
                                | PseudoRect::ExtendedDesktopSize {
                                    reason: 0 | 2,
                                    width: w,
                                    height: h,
                                    ..
                                }
                                | PseudoRect::ExtendedDesktopSize {
                                    reason: 1,
                                    status: 0,
                                    width: w,
                                    height: h,
                                    ..
                                } => {
                                    check_framebuffer_size(*w, *h).map_err(display)?;
                                    (width, height) = (*w, *h);
                                }
                                _ => {}
                            }
                            Event::Pseudo(value)
                        }
                        _ => {
                            if u32::from(rect.x) + u32::from(rect.width) > u32::from(width)
                                || u32::from(rect.y) + u32::from(rect.height) > u32::from(height)
                            {
                                return Err("VNC rectangle exceeds framebuffer bounds".into());
                            }
                            let decoded = if encoding == enc::TIGHT_PNG {
                                tight_png(reader, rect, &mut decoder).await?
                            } else {
                                decode_rect(&mut decoder, reader, rect, encoding)
                                    .await
                                    .map_err(display)?
                            };
                            let Some(decoded) = decoded else {
                                continue;
                            };
                            Event::Rect(decoded)
                        }
                    };
                    events.send(event).await.map_err(display)?;
                }
                Event::Frame
            }
            1 => {
                let (first, entries) = rfb::read_set_colour_map_entries(reader)
                    .await
                    .map_err(display)?;
                decoder.set_colour_map(first, &entries);
                continue;
            }
            2 => Event::Bell,
            3 => Event::Clipboard(rfb::read_server_cut_text(reader).await.map_err(display)?),
            150 => Event::EndContinuous,
            248 => {
                let (flags, body) = rfb::read_server_fence(reader).await.map_err(display)?;
                Event::Fence(flags, body)
            }
            250 => {
                let mut packet = [0; 3];
                reader.read_exact(&mut packet).await.map_err(display)?;
                Event::Power {
                    version: packet[1],
                    code: packet[2],
                }
            }
            _ => return Err(format!("Unsupported VNC server message {kind}")),
        };
        events.send(event).await.map_err(display)?;
    }
}

async fn vmware_cursor(
    reader: &mut (impl AsyncRead + Unpin),
    rect: Rect,
) -> Result<CursorShape, String> {
    if rect.area() > 1024 * 1024 {
        return Err("VNC cursor exceeds size limit".into());
    }
    let kind = reader.read_u16().await.map_err(display)? >> 8;
    let mut pixels = rfb::read_exact_vec(reader, rect.area() * 4)
        .await
        .map_err(display)?;
    if kind == 0 {
        let xor = rfb::read_exact_vec(reader, pixels.len())
            .await
            .map_err(display)?;
        for (and, xor) in pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(xor.as_chunks::<4>().0)
        {
            if and[..3] == [255; 3] && xor[..3] == [0; 3] {
                and.fill(0);
            } else {
                and.copy_from_slice(&[xor[2], xor[1], xor[0], 255]);
            }
        }
    } else if kind != 1 {
        return Err(format!("Unsupported VMware cursor format {kind}"));
    }
    Ok(CursorShape {
        width: rect.width,
        height: rect.height,
        hotspot_x: rect.x,
        hotspot_y: rect.y,
        pixels,
    })
}

async fn tight_png(
    reader: &mut (impl AsyncRead + Unpin + Send),
    rect: Rect,
    decoder: &mut DecoderState,
) -> Result<Option<DecodedRect>, String> {
    let control = reader.read_u8().await.map_err(display)?;
    if control >> 4 != 0x0a {
        let mut input = Cursor::new([control]).chain(reader);
        return decode_rect(decoder, &mut input, rect, enc::TIGHT)
            .await
            .map_err(display);
    }
    if control & 15 != 0 {
        // The decoder applies the low four reset bits before reading the fill colour.
        let mut reset = Cursor::new([0x80 | (control & 15), 0, 0, 0]);
        decode_rect(decoder, &mut reset, Rect::new(0, 0, 1, 1), enc::TIGHT)
            .await
            .map_err(display)?;
    }
    let first = reader.read_u8().await.map_err(display)?;
    let mut length = usize::from(first & 127);
    if first & 128 != 0 {
        let second = reader.read_u8().await.map_err(display)?;
        length |= usize::from(second & 127) << 7;
        if second & 128 != 0 {
            length |= usize::from(reader.read_u8().await.map_err(display)?) << 14;
        }
    }
    let data = rfb::read_exact_vec(reader, length).await.map_err(display)?;
    let png = PngDecoder::new(Cursor::new(&data)).map_err(display)?;
    if png.dimensions() != (u32::from(rect.width), u32::from(rect.height)) {
        return Err("VNC PNG dimensions do not match the rectangle".into());
    }
    let mut reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(rect.width.into());
    limits.max_image_height = Some(rect.height.into());
    reader.limits(limits);
    let rgba = reader.decode().map_err(display)?.into_rgba8().into_raw();
    Ok(Some(DecodedRect {
        rect,
        payload: RectPayload::Rgba(rgba),
    }))
}

#[derive(Default)]
pub(super) struct Counts {
    received: AtomicU64,
    sent: AtomicU64,
}

impl Counts {
    pub(super) fn totals(&self) -> (u64, u64) {
        (
            self.received.load(Ordering::Relaxed),
            self.sent.load(Ordering::Relaxed),
        )
    }
}

pub(super) struct Meter<S>(pub S, pub Arc<Counts>);

impl<S: AsyncRead + Unpin> AsyncRead for Meter<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            self.1
                .received
                .fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Meter<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(bytes)) = result {
            self.1.sent.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    use super::*;

    #[tokio::test]
    async fn unsupported_mac_metadata_preserves_rfb_layout_and_frame_boundary() {
        let mut packet = vec![0, 0, 0, 2];
        packet.extend([0, 0, 0, 0, 0x1e, 0, 0x08, 0x70]);
        packet.extend(enc::PSEUDO_EXTENDED_DESKTOP_SIZE.to_be_bytes());
        packet.extend([2, 0, 0, 0]);
        for (id, x) in [(4_u32, 0_u16), (8, 3840)] {
            packet.extend(id.to_be_bytes());
            packet.extend(x.to_be_bytes());
            packet.extend([0, 0, 0x0f, 0, 0x08, 0x70, 0, 0, 0, 0]);
        }
        packet.extend([0; 8]);
        packet.extend(apple::encoding::DISPLAY_LAYOUT.to_be_bytes());
        packet.extend([0, 2, 0, 1]); // short but complete Apple payload
        packet.push(2); // Bell, outside the framebuffer update
        let (tx, mut rx) = mpsc::channel(6);
        read(
            Cursor::new(packet),
            PixelFormat::bgra8888(),
            7680,
            2160,
            &tx,
        )
        .await
        .unwrap();
        let Some(Event::Pseudo(PseudoRect::ExtendedDesktopSize { screens, .. })) = rx.recv().await
        else {
            panic!("missing desktop layout")
        };
        assert_eq!(screens.len(), 2);
        assert_eq!((screens[1].id, screens[1].x), (8, 3840));
        assert!(matches!(rx.recv().await, Some(Event::Frame)));
        assert!(matches!(rx.recv().await, Some(Event::Bell)));
    }

    #[tokio::test]
    async fn tight_png_decodes_pixels_and_preserves_the_next_rectangle() {
        let pixels = [255, 0, 0, 255, 0, 31, 231, 255];
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&pixels, 2, 1, ExtendedColorType::Rgba8)
            .unwrap();
        assert!(png.len() < 128);
        let mut packet = vec![0xa1, png.len() as u8];
        packet.extend(png);
        packet.extend([0x80, 0, 255, 0]);
        let mut input = Cursor::new(packet);
        let mut decoder = DecoderState::new(PixelFormat::bgra8888());
        let rect = Rect::new(0, 0, 2, 1);
        let result = tight_png(&mut input, rect, &mut decoder)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result.payload, RectPayload::Rgba(rgba) if rgba == pixels));
        let result = tight_png(&mut input, rect, &mut decoder)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(result.payload, RectPayload::Rgba(rgba) if rgba == [0, 255, 0, 255].repeat(2))
        );
    }
}
