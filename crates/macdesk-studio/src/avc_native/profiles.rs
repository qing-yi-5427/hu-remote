//! Independent probe. DXVA format enumeration alone cannot prove that
//! an MFT exposes the same pixel format, or that a clip is decodable.
use super::*;
use windows::Win32::{
    Graphics::{
        Direct3D11::{
            D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
            D3D11_VIDEO_DECODER_DESC, ID3D11VideoDevice,
        },
        Dxgi::Common::{DXGI_FORMAT_AYUV, DXGI_FORMAT_NV12, DXGI_FORMAT_Y410, DXGI_FORMAT_Y416},
    },
    Media::MediaFoundation::{
        D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN_444, D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN10_444,
        D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN12_444,
    },
};

#[test]
#[ignore = "requires the private Windows desktop video harness"]
fn private_profiles() {
    let _window = Window::new();
    let adapter = adapter();
    let device = graphics::device(adapter.as_ref(), true, false).unwrap();
    let video: ID3D11VideoDevice = device.cast().unwrap();
    // The selected Windows bindings omit the 4:4:4 constants from the
    // D3D11 module. The D3D12 aliases below have byte-identical GUIDs to
    // D3D11_DECODER_PROFILE_HEVC_VLD_MAIN{,10,12}_444 in SDK 10.0.26100.
    let profiles = [
        (
            "H264",
            D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
            DXGI_FORMAT_NV12,
        ),
        (
            "HEVC Main",
            D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
            DXGI_FORMAT_NV12,
        ),
        (
            "HEVC 444",
            D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN_444,
            DXGI_FORMAT_AYUV,
        ),
        (
            "HEVC 444 10",
            D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN10_444,
            DXGI_FORMAT_Y410,
        ),
        (
            "HEVC 444 12",
            D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN12_444,
            DXGI_FORMAT_Y416,
        ),
    ];
    // SAFETY: Query only the selected device, using a stack descriptor
    // for the coded 4K stripe extent. This does not change monitor state.
    unsafe {
        let count = video.GetVideoDecoderProfileCount();
        assert!(count < 4096);
        let available = (0..count)
            .map(|i| video.GetVideoDecoderProfile(i).unwrap())
            .collect::<Vec<_>>();
        for (label, guid, format) in profiles {
            let advertised = available.contains(&guid);
            let compatible = advertised
                && video
                    .CheckVideoDecoderFormat(&guid, format)
                    .is_ok_and(|yes| yes.as_bool());
            let configs = compatible
                .then(|| {
                    video
                        .GetVideoDecoderConfigCount(&D3D11_VIDEO_DECODER_DESC {
                            Guid: guid,
                            SampleWidth: 3840,
                            SampleHeight: 544,
                            OutputFormat: format,
                        })
                        .ok()
                })
                .flatten();
            eprintln!(
                "DXVA {label}: advertised={advertised}, format={compatible}, configs={configs:?}"
            );
        }
    }
    eprintln!(
        "Microsoft HEVC MFT output query: {:?}",
        foundation::hevc_outputs(&device)
    );
}
