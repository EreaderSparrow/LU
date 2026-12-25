use lu_protocol::error::LuError;
use lu_protocol::lcd::AioLcdDeviceInfo;

/// Pluggable hardware transport contract for AIO Watercooler LCD screens
/// (native `nusb` `USBLCDNew` bulk driver, `liquidctl` bridge, or deterministic test double).
pub trait LcdTransport: Send {
    fn device_info(&self) -> &AioLcdDeviceInfo;

    /// Sends a single encoded frame (`RGB565` or `JPEG`) to the physical display.
    fn send_frame(
        &mut self,
        payload: &[u8],
        width: u32,
        height: u32,
        is_rgb565: bool,
    ) -> Result<(), LuError>;

    fn disconnect(&mut self);
}
