use axum::extract::ws::{Message, WebSocket};
use openh264::{decoder::Decoder, formats::YUVSource};

pub async fn serve(mut ws: WebSocket) {
    let Ok(mut decoder) = Decoder::new() else {
        return;
    };
    while let Some(Ok(message)) = ws.recv().await {
        let Message::Binary(data) = message else {
            if matches!(message, Message::Close(_)) {
                break;
            }
            continue;
        };
        if data.len() <= 8 {
            break;
        }
        let mut reply = data[..8].to_vec();
        // Each connection owns one stripe decoder. The worker leaves the relay threads
        // available to receive UDP and forward input while it decodes an access unit.
        let result = tokio::task::spawn_blocking(move || {
            let result = decoder.decode(&data[8..]).ok().flatten().and_then(|yuv| {
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 || w * h > 8_388_608 {
                    return None;
                }
                reply.reserve(4 + w * h * 3 / 2);
                reply.extend_from_slice(&(w as u16).to_be_bytes());
                reply.extend_from_slice(&(h as u16).to_be_bytes());
                let (sy, su, sv) = yuv.strides();
                for (plane, stride, width, height) in [
                    (yuv.y(), sy, w, h),
                    (yuv.u(), su, w.div_ceil(2), h.div_ceil(2)),
                    (yuv.v(), sv, w.div_ceil(2), h.div_ceil(2)),
                ] {
                    for row in plane.chunks(stride).take(height) {
                        reply.extend_from_slice(row.get(..width)?);
                    }
                }
                Some(())
            });
            if result.is_none() {
                reply.truncate(8);
            }
            (decoder, reply)
        })
        .await;
        let Ok((next, reply)) = result else {
            break;
        };
        decoder = next;
        if ws.send(Message::Binary(reply.into())).await.is_err() {
            break;
        }
    }
}
