//! GLES2 functions used on the owning context thread only.
use std::ffi::c_void;

pub(super) const TEXTURE: u32 = 0x0de1;
pub(super) const ROW_LENGTH: u32 = 0x0cf2;
pub(super) const LUMINANCE: u32 = 0x1909;
pub(super) const TEXTURE0: u32 = 0x84c0;
pub(super) const ALIGNMENT: u32 = 0x0cf5;
pub(super) const RGBA: u32 = 0x1908;
pub(super) const U8: u32 = 0x1401;
pub(super) const LINEAR: i32 = 0x2601;
pub(super) const CLAMP: i32 = 0x812f;
pub(super) const MIN_FILTER: u32 = 0x2801;
pub(super) const MAG_FILTER: u32 = 0x2800;
pub(super) const WRAP_S: u32 = 0x2802;
pub(super) const WRAP_T: u32 = 0x2803;

#[link(name = "GLESv2")]
unsafe extern "C" {
    pub(super) fn glActiveTexture(texture: u32);
    pub(super) fn glBindTexture(target: u32, texture: u32);
    pub(super) fn glTexParameteri(target: u32, pname: u32, value: i32);
    pub(super) fn glPixelStorei(pname: u32, param: i32);
    pub(super) fn glTexImage2D(
        target: u32,
        level: i32,
        internal: i32,
        w: i32,
        h: i32,
        border: i32,
        format: u32,
        kind: u32,
        data: *const c_void,
    );
    pub(super) fn glTexSubImage2D(
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: u32,
        kind: u32,
        data: *const c_void,
    );
    pub(super) fn glGetError() -> u32;
}
