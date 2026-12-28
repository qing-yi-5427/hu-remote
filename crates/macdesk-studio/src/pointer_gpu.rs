//! A tiny independent composition surface for custom cursors and synthetic
//! positioning. The YUV textures, swap-chain counters and cursor detector
//! never include this layer. All D3D calls run on the owning decoder thread.

use super::*;
use crate::native_video::{LocalPointer, PointerImage};

struct Bitmap {
    image: Arc<PointerImage>,
    chain: IDXGISwapChain1,
}

impl Bitmap {
    fn upload(
        context: &ID3D11DeviceContext,
        image: &Arc<PointerImage>,
    ) -> windows_core::Result<Self> {
        // SAFETY: PointerImage validates the exact buffer length and dimensions.
        // The update copies from memory before returning. The chain belongs to
        // this context's adapter and has no window association of its own.
        unsafe {
            let device = context.GetDevice()?;
            let dxgi: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let chain = factory.CreateSwapChainForComposition(
                &device,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: u32::from(image.width),
                    Height: u32::from(image.height),
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                },
                None::<&IDXGIOutput>,
            )?;
            let frame: ID3D11Texture2D = chain.GetBuffer(0)?;
            context.UpdateSubresource(
                &frame,
                0,
                None,
                image.bytes.as_ptr().cast(),
                u32::from(image.width) * 4,
                0,
            );
            chain.Present(0, DXGI_PRESENT(0)).ok()?;
            Ok(Self {
                image: image.clone(),
                chain,
            })
        }
    }
}

#[derive(Default)]
pub(super) struct Overlay {
    bitmap: Option<Bitmap>,
    transform: Option<IDCompositionMatrixTransform>,
    layers: Vec<IDCompositionVisual>,
    last: Option<LocalPointer>,
}

impl Overlay {
    /// Each visual inherits exactly the same clip as its video sibling.
    /// All siblings share one transform, independent of the number of holes.
    fn change(
        &mut self,
        visuals: &Visuals,
        context: &ID3D11DeviceContext,
        next: Option<&LocalPointer>,
    ) -> windows_core::Result<bool> {
        let count = visuals.panels.len();
        if self.last.as_ref() == next && (next.is_none() || self.layers.len() == count) {
            return Ok(false);
        }
        // SAFETY: This is called under the same exclusive state lock as video
        // placement. All visuals and the transform belong to this device.
        unsafe {
            let Some(next) = next else {
                for layer in &self.layers {
                    layer.SetContent(None::<&windows_core::IUnknown>)?;
                }
                self.last = None;
                return Ok(true);
            };
            let upload = self
                .bitmap
                .as_ref()
                .is_none_or(|b| !Arc::ptr_eq(&b.image, &next.image));
            if upload {
                self.bitmap = Some(Bitmap::upload(context, &next.image)?);
            }
            if self.transform.is_none() {
                self.transform = Some(visuals.device.CreateMatrixTransform()?);
            }
            let matrix = self.transform.as_ref().unwrap();
            let [x, y, w, h] = next.bounds;
            if self
                .last
                .as_ref()
                .is_none_or(|p| upload || p.bounds[2..] != next.bounds[2..])
            {
                matrix.SetMatrixElement2(0, 0, w as f32 / f32::from(next.image.width))?;
                matrix.SetMatrixElement2(1, 1, h as f32 / f32::from(next.image.height))?;
            }
            matrix.SetMatrixElement2(2, 0, x as f32)?;
            matrix.SetMatrixElement2(2, 1, y as f32)?;
            let first = if upload || self.last.is_none() {
                0
            } else {
                self.layers.len()
            };
            for (panel, content) in &visuals.panels[self.layers.len()..] {
                let cursor = visuals.device.CreateVisual()?;
                cursor.SetTransform(matrix)?;
                cursor.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                panel.AddVisual(&cursor, true, content)?;
                self.layers.push(cursor);
            }
            let chain = &self.bitmap.as_ref().unwrap().chain;
            for layer in &self.layers[first..] {
                layer.SetContent(chain)?;
            }
            self.last = Some(next.clone());
            Ok(true)
        }
    }
}

impl Presenter {
    pub(crate) fn pointer(&mut self, next: Option<&LocalPointer>) -> Report<()> {
        if self.pointer.last.as_ref() == next
            && (next.is_none() || self.pointer.layers.len() == self.visuals.panels.len())
        {
            return Ok(());
        }
        self.window.update(|state| {
            if self.generation != state.root.active {
                return Ok(());
            }
            let next = next.filter(|_| state.root.attached.is_some());
            if self
                .pointer
                .change(&self.visuals, &self.context, next)
                .map_err(|_| "DirectComposition cursor layer")?
            {
                // SAFETY: No generation change or competing visual edit can
                // occur until this transaction releases the window state.
                unsafe { state.device.Commit() }.map_err(|_| "DirectComposition cursor commit")?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avc_native::tests::Window;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

    fn pointer(color: [u8; 4]) -> Arc<PointerImage> {
        PointerImage::from_bgra(32, 32, color.repeat(32 * 32)).unwrap()
    }

    #[test]
    #[ignore = "requires the isolated HWND created by qa/native/pointer.py"]
    fn clipped_pointer_uses_one_bitmap_without_representing_the_video() {
        let window = Window::new();
        let surface = WindowSurface::new(window.0 as isize);
        let _lifetime = surface.begin_media().unwrap();
        let peer = surface.peer();
        let (generation, mut visuals) = surface.reserve().unwrap();
        let (mut device, mut context) = (None, None);
        // SAFETY: The test owns the D3D device and all composition resources on
        // one thread. Window::new verifies isolation before creating an HWND.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
        }
        let context = context.unwrap();
        let background = Bitmap::upload(&context, &pointer([30, 120, 170, 255])).unwrap();
        let mut geometry = Placement {
            image: [0, 0, 960, 540],
            clip: [20, 10, 900, 500],
            exclusions: Vec::new(),
            rounded_menu: None,
        };
        let mut overlay = Overlay::default();
        let image = pointer([0, 10, 240, 168]);
        surface
            .update(|state| {
                assert!(visuals.configure(&background.chain, (32, 32), &geometry)?);
                assert!(state.publish(generation, &visuals.root, &peer, true, true, || Ok(()))?);
                // SAFETY: The surface lock serializes visual edits with root changes.
                // This private test only checks application-owned swap chains.
                unsafe {
                    let video_presents = background.chain.GetLastPresentCount().unwrap();
                    let first = image.place([-4, 30, 48, 48]).unwrap();
                    assert!(overlay.change(&visuals, &context, Some(&first)).unwrap());
                    state.device.Commit().unwrap();
                    state.device.WaitForCommitCompletion().unwrap();
                    assert_eq!(overlay.layers.len(), 1);
                    assert!(!overlay.change(&visuals, &context, Some(&first)).unwrap());
                    let retained = overlay.bitmap.as_ref().unwrap().chain.clone();
                    let before = retained.GetLastPresentCount().unwrap();
                    assert!(before > 0);
                    geometry.exclusions.push([200, 100, 280, 200]);
                    assert!(visuals.configure(&background.chain, (32, 32), &geometry)?);
                    assert!(overlay.change(&visuals, &context, Some(&first)).unwrap());
                    assert_eq!(overlay.layers.len(), 4);
                    for i in 0..128 {
                        let moved = image.place([40 + 4 * i, 45 + 2 * i, 48, 48]).unwrap();
                        assert!(overlay.change(&visuals, &context, Some(&moved)).unwrap());
                        state.device.Commit().unwrap();
                    }
                    assert_eq!(retained.GetLastPresentCount().unwrap(), before);
                    assert_eq!(retained, overlay.bitmap.as_ref().unwrap().chain);
                    assert!(overlay.change(&visuals, &context, None).unwrap());
                    assert!(!overlay.change(&visuals, &context, None).unwrap());
                    state.device.Commit().unwrap();
                    let changed = pointer([20, 50, 70, 255])
                        .place([300, 210, 16, 16])
                        .unwrap();
                    assert!(overlay.change(&visuals, &context, Some(&changed)).unwrap());
                    state.device.Commit().unwrap();
                    state.device.WaitForCommitCompletion().unwrap();
                    assert_ne!(retained, overlay.bitmap.as_ref().unwrap().chain);
                    assert_eq!(
                        background.chain.GetLastPresentCount().unwrap(),
                        video_presents
                    );
                }
                assert!(!state.publish(
                    generation,
                    &visuals.root,
                    &peer,
                    false,
                    true,
                    || Ok(())
                )?);
                Ok(())
            })
            .unwrap();
    }
}
