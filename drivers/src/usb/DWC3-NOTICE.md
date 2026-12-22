# Sources of the DWC3 and USB device code

Every line here is EggOS's own. What the hardware and the class need was learned from:

- `dwc3.rs` (#239): the DesignWare USB3 core's global registers, reset order and quirks, from Linux's `drivers/usb/dwc3/core.c` and `core.h`; Qualcomm's wrapper registers, from `drivers/usb/dwc3/dwc3-qcom.c`.
- `dwc3_device.rs` (#239): the device registers, endpoint commands, transfer descriptors, events and the control transfer's stages, from `drivers/usb/dwc3/gadget.c`, `gadget.h`, `ep0.c` and `core.h`.
- `network_function.rs` (#239): the network control model, its requests, notifications and transfer blocks, from the USB-IF's *Network Control Model Devices 1.0* and *Communications Class 1.2* specifications, and `include/uapi/linux/usb/cdc.h` for the names; descriptors from the *USB 2.0* and *USB 3.2* specifications.
- `xhci.rs`'s port changes and slot removal (#239): the *xHCI 1.2* specification, sections 4.3, 4.6.4 and 4.19, and the *USB 2.0* specification, section 11.24, for hubs.

The device's identity, 1209:0001, is pid.codes' number for tests.
