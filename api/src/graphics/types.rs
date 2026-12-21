/// A unique identifier for a surface allocated by a GPU driver
#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(transparent)]
pub struct SurfaceId(pub u32);

/// A surface allocated by the GPU, which can be Presented to a display
#[derive(Copy, Clone)]
#[repr(C)]
pub struct Surface {
    pub id: SurfaceId,
    pub paddr: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
}

impl core::default::Default for Surface {
    fn default() -> Self {
        Self {
            id: SurfaceId(0),
            paddr: 0,
            width: 0,
            height: 0,
            stride: 0,
            format: PixelFormat::Custom,
        }
    }
}

/// A unique identifier for a display output managed by a GPU driver
#[derive(Copy, Clone, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct OutputId(pub u32);

impl core::ops::Deref for OutputId {
    type Target = u32;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Information about a display output managed by a GPU driver,
/// returned by the GetOutputs method
#[derive(Copy, Clone, Default)]
#[repr(C)]
pub struct OutputInfo {
    pub id: OutputId,
    pub flags: u32,
    pub preferred_width: u16,
    pub preferred_height: u16,
}

/// Information about a display mode supported by a GPU driver,
/// returned by the GetModes method
#[derive(Copy, Clone)]
#[repr(C)]
pub struct ModeInfo {
    pub width: u16,
    pub height: u16,
    pub format: PixelFormat,
}

impl core::default::Default for ModeInfo {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            format: PixelFormat::Custom,
        }
    }
}

/// Information about the capabilities of a GPU driver,
/// returned by the GetCapabilities method
#[repr(C)]
pub struct Capabilities {
    pub flags: u32,
    pub num_outputs: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub supported_formats: u32, // bitmask of supported formats
    pub _reserved: [u32; 3],
}

#[repr(u32)]
pub enum CapabilitiesFlags {
    Supports3D = 1 << 0,
    SupportsAcceleration = 1 << 1,
}

/// A pixel format supported by a GPU driver
#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u32)]
pub enum PixelFormat {
    Rgb555 = 1,
    Bgr555,
    Rgb565,
    Bgr565,
    Rgb888,
    Bgr888,
    Rgbx8888,
    Bgrx8888,
    Xrgb8888,

    Custom = 0xffff,
}

impl PixelFormat {
    pub fn bpp(&self) -> u32 {
        match self {
            Self::Rgb555 | Self::Bgr555 => 15,
            Self::Rgb565 | Self::Bgr565 => 16,
            Self::Rgb888 | Self::Bgr888 => 24,
            Self::Rgbx8888 | Self::Bgrx8888 | Self::Xrgb8888 => 32,

            Self::Custom => 32,
        }
    }
}

impl From<u32> for PixelFormat {
    fn from(value: u32) -> Self {
        match value {
            1 => PixelFormat::Rgb555,
            2 => PixelFormat::Bgr555,
            3 => PixelFormat::Rgb565,
            4 => PixelFormat::Bgr565,
            5 => PixelFormat::Rgb888,
            6 => PixelFormat::Bgr888,
            7 => PixelFormat::Rgbx8888,
            8 => PixelFormat::Bgrx8888,
            9 => PixelFormat::Xrgb8888,
            _ => PixelFormat::Custom,
        }
    }
}
