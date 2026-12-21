//! The graphics subsystem works by sending commands to the driver over IPC.
//!
//! The typical startup sequence is:
//!
//!  1. GetCapabilities -> Learn what the driver can do, including acceleration
//!       and 3d. Fetch supported formats.
//!  2. GetOutputs -> Enumerate outputs, pick a connected output id
//!  3. GetModes(output_id) -> Supported modes for that output
//!  4. CreateSurface(width, height, format) -> Create a back buffer surface,
//!       using the dimensions and pixel format of one of the supported modes.
//!       Returns a Surface. The granted dimensions may differ from the
//!       request, and the stride in the Surface must be honored.
//!  5. SetScanout(output_id, surface_id, width, height) -> Display the
//!       surface on the output, changing the display mode if necessary.
//!  6. Map the surface's physical address to the process's virtual address
//!       space, and write pixels to it.
//!  7. Present -> Make the current contents of every surface attached to an
//!       output visible. The caller's signal is woken once the driver has
//!       finished.
//!
//! Every method takes the physical address of a u32 signal as its first
//! argument. The driver writes a non-zero result to it and wakes it as a
//! futex when the request has been handled; 0xffff_ffff indicates failure.

use super::types::{Capabilities, ModeInfo, OutputInfo, PixelFormat, Surface, SurfaceId};

/// Commands that can be handled by a GPU driver.
/// These start at 0x100 to avoid conflicts with legacy commands that correspond
/// to raw VBE methods.
#[repr(u32)]
pub enum GraphicsMethod {
    // Display / Device
    /// Query what features the graphics driver and hardware support
    GetCapabilities = 0x100,
    /// Enumerate the connected displays / scanouts
    GetOutputs = 0x101,
    /// Return available resolutions, refresh rates, and pixel formats for an output
    GetModes = 0x102,
    /// Associate a surface with a physical output
    SetScanout = 0x103,
    /// Allocate a render target or framebuffer that can be drawn and presented
    CreateSurface = 0x104,
    /// Free a previously created rendering surface
    DestroySurface = 0x105,
    /// Display the contents of a surface on its associated output
    Present = 0x106,

    // Context
    /// Create a graphics context tor accelerated rendering state
    CreateContext = 0x200,
    /// Release a graphics context and any associated driver state
    DestroyContext = 0x201,
    /// Make a context active for subsequent commands from the calling task
    MakeContextCurrent = 0x202,

    // Buffers
    /// Allocate GPU memory for vertex data, index data, uniform buffers, etc.
    CreateBuffer = 0x300,
    /// Free GPU memory previously allocated with CreateBuffer
    DestroyBuffer = 0x301,
    /// Upload the entire contents of a buffer, possibly reallocating its backing storage
    BufferData = 0x302,
    /// Replace a portion of an existing buffer without affecting the rest
    BufferSubData = 0x303,
    /// Bind a buffer to a specific target so subsequent commands can use it by default
    BindBuffer = 0x304,
    /// Bind a contiguous region of a buffer to a numbered binding point. This is used for uniform buffers and shader storage buffers.
    BindBufferRange = 0x305,

    // Textures
    /// Allocate GPU memory for a texture that can be sampled by shaders
    CreateTexture = 0x400,
    /// Free GPU memory previously allocated with CreateTexture
    DestroyTexture = 0x401,
    /// Upload the entire contents of a 2D texture, possibly reallocating its backing storage
    TextureImage2D = 0x402,
    /// Update a rectangular region of an existing texture without replacing the entire thing
    TextureSubImage2D = 0x403,
    /// Bind a texture to a specific target so subsequent commands can use it by default
    BindTexture = 0x404,

    // Shaders / Programs
    /// Allocate GPU memory for a shader object
    CreateShader = 0x500,
    /// Free GPU memory previously allocated with CreateShader
    DestroyShader = 0x501,
    /// Upload source code for a shader, specifying the shader stage and format
    ShaderSource = 0x502,
    /// Compile the source code of a shader into a GPU-executable form
    CompileShader = 0x503,
    /// Allocate GPU memory for a program object that can link shaders together
    CreateProgram = 0x504,
    /// Free GPU memory previously allocated with CreateProgram
    DestroyProgram = 0x505,
    /// Attach a compiled shader to a program so it can be linked and used for rendering
    AttachShader = 0x506,
    /// Link the attached shaders of a program into a GPU-executable form
    LinkProgram = 0x507,
    /// Make a program active for subsequent rendering commands
    UseProgram = 0x508,

    // Vertex Attributes
    /// Allocate GPU memory for a vertex array object that can store vertex attribute state
    CreateVertexArray = 0x600,
    /// Free GPU memory previously allocated with CreateVertexArray
    DestroyVertexArray = 0x601,
    /// Bind a vertex array object so subsequent commands can use its state
    BindVertexArray = 0x602,
    /// Define the layout of a vertex attribute in a vertex buffer, including its type, size, and stride
    VertexAttribPointer = 0x603,
    /// Enable a vertex attribute so it can be used for rendering
    EnableVertexAttrib = 0x604,
    /// Disable a vertex attribute so it will not be used for rendering
    DisableVertexAttrib = 0x605,

    // Render State
    /// Set the viewport rectangle for rendering, in pixels
    SetViewport = 0x700,
    /// Set the scissor rectangle for rendering, in pixels
    SetScissor = 0x701,
    /// Clear the color, depth, and stencil buffers to specified values
    Clear = 0x702,

    // Rendering
    /// Draw primitives from the currently bound vertex array and buffers
    DrawArrays = 0x800,
    /// Draw indexed primitives from the currently bound vertex array and buffers
    DrawElements = 0x801,

    // Diagnostics
    /// Retrieve and clear the last error message from the current context
    GetError = 0x900,
}

pub fn submit_graphics_method(method: GraphicsMethod, signal: *mut u32, args: [u32; 5]) {}
