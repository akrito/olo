use ash::vk;
use std::mem;

/// Olo: how long a frame waits for an image of its swapchain: a kept
/// image is free at once, and one the compositor is still showing within
/// a frame or two.
const ACQUIRE_TIMEOUT_NS: u64 = 1_000_000_000;

impl super::Surface {
    pub fn info(&self) -> crate::SurfaceInfo {
        crate::SurfaceInfo {
            format: self.swapchain.format,
            alpha: self.swapchain.alpha,
        }
    }

    /// Olo: the colour space its swapchain was made in (what was asked,
    /// or sRGB where the surface didn't offer Display P3).
    pub fn color_space(&self) -> crate::ColorSpace {
        self.swapchain.color_space
    }

    /// The requested size cannot be presented until the window changes.
    pub fn invalid_extent(&self) -> bool {
        self.invalid_extent
    }

    unsafe fn deinit_swapchain(&mut self, context: &super::Context) -> bool {
        let raw_device = &context.device.core;
        // Submit and present use the device's one queue under this lock.
        // The timeline alone doesn't cover the presentation engine's wait.
        if self.swapchain.raw != vk::SwapchainKHR::null() {
            let _queue = context.queue.lock().unwrap();
            match raw_device.device_wait_idle() {
                Ok(()) => {}
                Err(vk::Result::ERROR_DEVICE_LOST) => crate::lose_device(),
                Err(e) => {
                    // We can't prove the images are idle. Leave them for
                    // process teardown and request the usual device restart.
                    log::error!("Can't wait for the swapchain: {e:?}");
                    crate::lose_device();
                    return false;
                }
            }
        }
        self.device
            .destroy_swapchain(mem::take(&mut self.swapchain.raw), None);
        for frame in self.frames.drain(..) {
            raw_device.destroy_image_view(frame.view, None);
            raw_device.destroy_semaphore(frame.acquire_semaphore, None);
            raw_device.destroy_semaphore(frame.present_semaphore, None);
        }
        true
    }

    pub fn acquire_frame(&mut self) -> super::Frame {
        // Olo: no swapchain (making one failed: a size beyond what the GPU
        // takes, the window gone): no frame (`Frame::is_lost`), never the
        // driver asked for an image of nothing. Mesa's Intel driver
        // crashed on a null swapchain: Tracker's, for a popup 47,508
        // pixels tall (2026-11-14).
        if crate::device_lost()
            || self.invalid_extent
            || self.swapchain.raw == vk::SwapchainKHR::null()
            || self.frames.is_empty()
        {
            return super::Frame {
                internal: super::InternalFrame::default(),
                swapchain: self.swapchain,
                image_index: None,
                status: super::FrameStatus::Lost,
            };
        }
        let acquire_semaphore = self.next_semaphore;
        match unsafe {
            self.device.acquire_next_image(
                self.swapchain.raw,
                ACQUIRE_TIMEOUT_NS,
                acquire_semaphore,
                vk::Fence::null(),
            )
        } {
            Ok((index, suboptimal)) => {
                self.next_semaphore = mem::replace(
                    &mut self.frames[index as usize].acquire_semaphore,
                    acquire_semaphore,
                );
                super::Frame {
                    internal: self.frames[index as usize],
                    swapchain: self.swapchain,
                    image_index: Some(index),
                    status: if suboptimal {
                        super::FrameStatus::Suboptimal
                    } else {
                        super::FrameStatus::Ok
                    },
                }
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                log::warn!("Acquire failed because the surface is out of date");
                super::Frame {
                    internal: super::InternalFrame::default(),
                    swapchain: self.swapchain,
                    image_index: None,
                    status: super::FrameStatus::OutOfDate,
                }
            }
            // Olo: the window's surface is gone (its compositor went away
            // and came back): no frame (`Frame::is_lost`), nothing drawn,
            // until the window is made again, never a panic (Telegram's,
            // 2026-11-02).
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
                log::warn!("Acquire failed because the surface is lost");
                super::Frame {
                    internal: super::InternalFrame::default(),
                    swapchain: self.swapchain,
                    image_index: None,
                    status: super::FrameStatus::Lost,
                }
            }
            // Olo: lost (a driver reset): no frame, and the program
            // starts anew (`crate::lose_device`).
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                crate::lose_device();
                super::Frame {
                    internal: super::InternalFrame::default(),
                    swapchain: self.swapchain,
                    image_index: None,
                    status: super::FrameStatus::Lost,
                }
            }
            // Olo: no image within a second: the compositor holds them all
            // and isn't giving them back, gone (killed for not answering,
            // its release points never to come) or stuck. Waiting forever
            // (as `!0` did) stuck the window's drawing thread for good:
            // Deskbar, mid-frame as app_server was ended after a sleep,
            // never drew again (Ben, 2026-11-13). Lost instead: the frame
            // is skipped and the surface made again (`remake_surface`).
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                log::warn!("Acquire timed out: the compositor isn't giving its images back");
                super::Frame {
                    internal: super::InternalFrame::default(),
                    swapchain: self.swapchain,
                    image_index: None,
                    status: super::FrameStatus::Lost,
                }
            }
            // Olo: no frame rather than a panic, whatever it is.
            Err(other) => {
                log::error!("Acquire failed: {other}");
                super::Frame {
                    internal: super::InternalFrame::default(),
                    swapchain: self.swapchain,
                    image_index: None,
                    status: super::FrameStatus::Lost,
                }
            }
        }
    }
}

impl super::Context {
    pub fn create_surface<
        I: raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle,
    >(
        &self,
        window: &I,
    ) -> Result<super::Surface, crate::NotSupportedError> {
        let khr_swapchain = self
            .device
            .swapchain
            .clone()
            .ok_or(crate::NotSupportedError::NoSupportedDeviceFound)?;

        let raw = unsafe {
            ash_window::create_surface(
                &self.entry,
                &self.instance.core,
                window.display_handle().unwrap().as_raw(),
                window.window_handle().unwrap().as_raw(),
                None,
            )
            .map_err(super::PlatformError::Init)?
        };

        let khr_surface = self
            .instance
            .surface
            .as_ref()
            .ok_or(crate::NotSupportedError::PlatformNotSupported)?;
        if unsafe {
            khr_surface.get_physical_device_surface_support(
                self.physical_device,
                self.queue_family_index,
                raw,
            ) != Ok(true)
        } {
            log::warn!("Rejected for not presenting to the window surface");
            return Err(crate::NotSupportedError::PlatformNotSupported);
        }

        let mut surface_info = vk::PhysicalDeviceSurfaceInfo2KHR {
            surface: raw,
            ..Default::default()
        };
        let mut fullscreen_exclusive_win32 = vk::SurfaceFullScreenExclusiveWin32InfoEXT::default();
        surface_info = surface_info.push_next(&mut fullscreen_exclusive_win32);
        let mut fullscreen_exclusive_ext = vk::SurfaceCapabilitiesFullScreenExclusiveEXT::default();
        let mut capabilities2_khr =
            vk::SurfaceCapabilities2KHR::default().push_next(&mut fullscreen_exclusive_ext);
        let _ = unsafe {
            self.instance
                .get_surface_capabilities2
                .as_ref()
                .unwrap()
                .get_physical_device_surface_capabilities2(
                    self.physical_device,
                    &surface_info,
                    &mut capabilities2_khr,
                )
        };
        log::debug!("{:?}", capabilities2_khr.surface_capabilities);

        let semaphore_create_info = vk::SemaphoreCreateInfo::default();
        let next_semaphore = unsafe {
            self.device
                .core
                .create_semaphore(&semaphore_create_info, None)
                .unwrap()
        };

        Ok(super::Surface {
            device: khr_swapchain,
            raw,
            frames: Vec::new(),
            next_semaphore,
            swapchain: super::Swapchain {
                raw: vk::SwapchainKHR::null(),
                format: crate::TextureFormat::Rgba8Unorm,
                alpha: crate::AlphaMode::Ignored,
                target_size: [0; 2],
                color_space: crate::ColorSpace::Srgb,
            },
            invalid_extent: false,
            full_screen_exclusive: fullscreen_exclusive_ext.full_screen_exclusive_supported != 0,
        })
    }

    pub fn destroy_surface(&self, surface: &mut super::Surface) {
        unsafe {
            if !surface.deinit_swapchain(self) {
                return;
            }
            self.device
                .core
                .destroy_semaphore(surface.next_semaphore, None)
        };
        if let Some(ref surface_instance) = self.instance.surface {
            unsafe { surface_instance.destroy_surface(surface.raw, None) };
        }
    }

    /// Olo: the surface's swapchain let go, its images' memory with it
    /// (a window that rests: three or four images of its size, 50 MiB
    /// each for a window filling a 5K display). Nothing is acquired or
    /// drawn (`Frame::is_lost`) until `reconfigure_surface` makes one
    /// again; what the window last showed stays showing, the compositor
    /// keeping that buffer.
    pub fn release_surface(&self, surface: &mut super::Surface) {
        unsafe { surface.deinit_swapchain(self) };
    }

    pub fn reconfigure_surface(&self, surface: &mut super::Surface, config: crate::SurfaceConfig) {
        let khr_surface = self.instance.surface.as_ref().unwrap();

        // Olo: a surface whose window or compositor is gone answers with
        // an error (ERROR_EXTENSION_NOT_PRESENT was seen as app_server
        // restarted under Deskbar); it keeps the swapchain it has, which
        // nothing will present to, rather than taking the program down.
        let capabilities = match unsafe {
            khr_surface.get_physical_device_surface_capabilities(self.physical_device, surface.raw)
        } {
            Ok(c) => c,
            Err(e) => {
                log::warn!(
                    "the surface can't be reconfigured ({e:?}): its window or compositor is gone"
                );
                return;
            }
        };
        surface.invalid_extent = config.size.width == 0
            || config.size.height == 0
            || config.size.width > u16::MAX.into()
            || config.size.height > u16::MAX.into()
            || config.size.width < capabilities.min_image_extent.width
            || config.size.width > capabilities.max_image_extent.width
            || config.size.height < capabilities.min_image_extent.height
            || config.size.height > capabilities.max_image_extent.height;
        if surface.invalid_extent {
            log::warn!(
                "Requested size {}x{} is outside of surface capabilities",
                config.size.width,
                config.size.height
            );
            return;
        }

        let (alpha, composite_alpha) = if config.transparent {
            if capabilities
                .supported_composite_alpha
                .contains(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED)
            {
                (
                    crate::AlphaMode::PostMultiplied,
                    vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
                )
            } else if capabilities
                .supported_composite_alpha
                .contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED)
            {
                (
                    crate::AlphaMode::PreMultiplied,
                    vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
                )
            } else {
                log::error!(
                    "No composite alpha flag for transparency: {:?}",
                    capabilities.supported_composite_alpha
                );
                (
                    crate::AlphaMode::Ignored,
                    vk::CompositeAlphaFlagsKHR::OPAQUE,
                )
            }
        } else {
            (
                crate::AlphaMode::Ignored,
                vk::CompositeAlphaFlagsKHR::OPAQUE,
            )
        };

        let (requested_frame_count, mode_preferences) = match config.display_sync {
            crate::DisplaySync::Block => (3, [vk::PresentModeKHR::FIFO].as_slice()),
            crate::DisplaySync::Recent => (
                3,
                [
                    vk::PresentModeKHR::MAILBOX,
                    vk::PresentModeKHR::FIFO_RELAXED,
                    vk::PresentModeKHR::IMMEDIATE,
                ]
                .as_slice(),
            ),
            crate::DisplaySync::Tear => (2, [vk::PresentModeKHR::IMMEDIATE].as_slice()),
        };
        let effective_frame_count = requested_frame_count.max(capabilities.min_image_count);

        // Olo: these too fail once the surface is lost (between the
        // capabilities above and here: Telegram's panic, 2026-11-02).
        let present_modes = match unsafe {
            khr_surface.get_physical_device_surface_present_modes(self.physical_device, surface.raw)
        } {
            Ok(m) => m,
            Err(e) => {
                log::warn!(
                    "the surface can't be reconfigured ({e:?}): its window or compositor is gone"
                );
                return;
            }
        };
        // (FIFO is always there.)
        let present_mode = mode_preferences
            .iter()
            .copied()
            .find(|mode| present_modes.contains(mode))
            .unwrap_or(vk::PresentModeKHR::FIFO);
        log::info!("Using surface present mode {:?}", present_mode);

        let queue_families = [self.queue_family_index];

        let mut supported_formats = Vec::new();
        // (Olo: a new colour space is a new format, chosen again.)
        let same_space = surface.swapchain.color_space == config.color_space
            || config.color_space == crate::ColorSpace::Linear;
        let (format, surface_format) = if surface.swapchain.target_size[0] > 0 && same_space {
            let format = surface.swapchain.format;
            log::info!("Retaining current format: {:?}", format);
            let vk_color_space = match (format, config.color_space) {
                (crate::TextureFormat::Bgra8Unorm, crate::ColorSpace::Srgb) => {
                    vk::ColorSpaceKHR::SRGB_NONLINEAR
                }
                (crate::TextureFormat::Bgra8Unorm, crate::ColorSpace::Linear) => {
                    vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT
                }
                (crate::TextureFormat::Bgra8UnormSrgb, crate::ColorSpace::Linear) => {
                    vk::ColorSpaceKHR::default()
                }
                // Olo: Display P3 (ten bits, as chosen), where the
                // surface offers it, else sRGB.
                (crate::TextureFormat::Rgb10a2Unorm, crate::ColorSpace::DisplayP3) => {
                    vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT
                }
                (crate::TextureFormat::Bgra8Unorm, crate::ColorSpace::DisplayP3) => {
                    if offers_p3(self, surface.raw) {
                        vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT
                    } else {
                        vk::ColorSpaceKHR::SRGB_NONLINEAR
                    }
                }
                (crate::TextureFormat::Rgb10a2Unorm, crate::ColorSpace::Hdr10) => {
                    vk::ColorSpaceKHR::HDR10_ST2084_EXT
                }
                _ => panic!(
                    "Unexpected format {:?} under color space {:?}",
                    format, config.color_space
                ),
            };
            (
                format,
                vk::SurfaceFormatKHR {
                    format: super::map_texture_format(format),
                    color_space: vk_color_space,
                },
            )
        } else {
            supported_formats = match unsafe {
                khr_surface.get_physical_device_surface_formats(self.physical_device, surface.raw)
            } {
                Ok(f) => f,
                Err(e) => {
                    log::warn!("the surface can't be reconfigured ({e:?}): its window or compositor is gone");
                    return;
                }
            };
            match config.color_space {
                crate::ColorSpace::Linear => {
                    let surface_format = vk::SurfaceFormatKHR {
                        format: vk::Format::B8G8R8A8_UNORM,
                        color_space: vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
                    };
                    if supported_formats.contains(&surface_format) {
                        log::info!("Using linear SRGB color space");
                        (crate::TextureFormat::Bgra8Unorm, surface_format)
                    } else {
                        (
                            crate::TextureFormat::Bgra8UnormSrgb,
                            vk::SurfaceFormatKHR {
                                format: vk::Format::B8G8R8A8_SRGB,
                                color_space: vk::ColorSpaceKHR::default(),
                            },
                        )
                    }
                }
                crate::ColorSpace::Srgb => (
                    crate::TextureFormat::Bgra8Unorm,
                    vk::SurfaceFormatKHR {
                        format: vk::Format::B8G8R8A8_UNORM,
                        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
                    },
                ),
                crate::ColorSpace::DisplayP3 => {
                    // Ten bits a channel where offered: sRGB's colours
                    // drawn as P3's numbers and read back come out exact.
                    let p3_10 = vk::SurfaceFormatKHR {
                        format: vk::Format::A2B10G10R10_UNORM_PACK32,
                        color_space: vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT,
                    };
                    let p3 = vk::SurfaceFormatKHR {
                        format: vk::Format::B8G8R8A8_UNORM,
                        color_space: vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT,
                    };
                    let srgb = vk::SurfaceFormatKHR {
                        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
                        ..p3
                    };
                    if supported_formats.contains(&p3_10) {
                        (crate::TextureFormat::Rgb10a2Unorm, p3_10)
                    } else {
                        (
                            crate::TextureFormat::Bgra8Unorm,
                            if supported_formats.contains(&p3) {
                                p3
                            } else {
                                srgb
                            },
                        )
                    }
                }
                // Ten bits of PQ (eight would band), or sRGB.
                crate::ColorSpace::Hdr10 => {
                    let hdr10 = vk::SurfaceFormatKHR {
                        format: vk::Format::A2B10G10R10_UNORM_PACK32,
                        color_space: vk::ColorSpaceKHR::HDR10_ST2084_EXT,
                    };
                    if supported_formats.contains(&hdr10) {
                        (crate::TextureFormat::Rgb10a2Unorm, hdr10)
                    } else {
                        (
                            crate::TextureFormat::Bgra8Unorm,
                            vk::SurfaceFormatKHR {
                                format: vk::Format::B8G8R8A8_UNORM,
                                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
                            },
                        )
                    }
                }
            }
        };
        let got_color_space = match surface_format.color_space {
            vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT => crate::ColorSpace::DisplayP3,
            vk::ColorSpaceKHR::HDR10_ST2084_EXT => crate::ColorSpace::Hdr10,
            vk::ColorSpaceKHR::SRGB_NONLINEAR
                if config.color_space != crate::ColorSpace::Linear =>
            {
                crate::ColorSpace::Srgb
            }
            _ => config.color_space,
        };
        if !supported_formats.is_empty() && !supported_formats.contains(&surface_format) {
            log::error!("Surface formats are incompatible: {:?}", supported_formats);
        }

        let vk_usage = super::resource::map_texture_usage(config.usage, crate::TexelAspects::COLOR);
        if !capabilities.supported_usage_flags.contains(vk_usage) {
            log::error!(
                "Surface usages are incompatible: {:?}",
                capabilities.supported_usage_flags
            );
        }

        let mut full_screen_exclusive_info = vk::SurfaceFullScreenExclusiveInfoEXT {
            full_screen_exclusive: if config.allow_exclusive_full_screen {
                vk::FullScreenExclusiveEXT::ALLOWED
            } else {
                vk::FullScreenExclusiveEXT::DISALLOWED
            },
            ..Default::default()
        };

        let mut create_info = vk::SwapchainCreateInfoKHR {
            surface: surface.raw,
            min_image_count: effective_frame_count,
            image_format: surface_format.format,
            image_color_space: surface_format.color_space,
            image_extent: vk::Extent2D {
                width: config.size.width,
                height: config.size.height,
            },
            image_array_layers: 1,
            image_usage: vk_usage,
            pre_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
            composite_alpha,
            present_mode,
            old_swapchain: surface.swapchain.raw,
            ..Default::default()
        }
        .queue_family_indices(&queue_families);

        if surface.full_screen_exclusive {
            assert!(self.device.full_screen_exclusive.is_some());
            create_info = create_info.push_next(&mut full_screen_exclusive_info);
            log::info!(
                "Configuring exclusive full screen: {}",
                config.allow_exclusive_full_screen
            );
        }
        // Olo: per Vulkan spec (VUID-VkSwapchainCreateInfoKHR-oldSwapchain-01933),
        // `old_swapchain` is retired by `vkCreateSwapchainKHR` even when creation
        // fails; passing a retired swapchain again is UB (SIGSEGV on NVIDIA).
        // Always destroy it before returning.
        let created = unsafe { surface.device.create_swapchain(&create_info, None) };
        unsafe {
            if !surface.deinit_swapchain(self) || crate::device_lost() {
                return;
            }
        }
        let raw_swapchain = match created {
            Ok(s) => s,
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                crate::lose_device();
                return;
            }
            Err(e) => {
                log::warn!("the surface's swapchain can't be made ({e:?}): its window or compositor is gone");
                return;
            }
        };

        let images = match unsafe { surface.device.get_swapchain_images(raw_swapchain) } {
            Ok(i) => i,
            Err(e) => {
                // No frames: none is acquired or drawn (`Frame::is_lost`).
                log::warn!("the surface's swapchain has no images ({e:?})");
                unsafe { surface.device.destroy_swapchain(raw_swapchain, None) };
                return;
            }
        };
        let target_size = [config.size.width as u16, config.size.height as u16];
        let subresource_range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        for image in images {
            let view_create_info = vk::ImageViewCreateInfo {
                image,
                view_type: vk::ImageViewType::TYPE_2D,
                format: surface_format.format,
                subresource_range,
                ..Default::default()
            };
            let view = unsafe {
                self.device
                    .core
                    .create_image_view(&view_create_info, None)
                    .unwrap()
            };
            let semaphore_create_info = vk::SemaphoreCreateInfo::default();
            let acquire_semaphore = unsafe {
                self.device
                    .core
                    .create_semaphore(&semaphore_create_info, None)
                    .unwrap()
            };
            let present_semaphore = unsafe {
                self.device
                    .core
                    .create_semaphore(&semaphore_create_info, None)
                    .unwrap()
            };
            surface.frames.push(super::InternalFrame {
                acquire_semaphore,
                present_semaphore,
                image,
                view,
            });
        }
        surface.swapchain = super::Swapchain {
            raw: raw_swapchain,
            format,
            alpha,
            target_size,
            color_space: got_color_space,
        };
    }
}

/// Olo: whether `raw` offers Display P3 (B8G8R8A8_UNORM in
/// `DISPLAY_P3_NONLINEAR_EXT`): the compositor takes windows' colours.
fn offers_p3(context: &super::Context, raw: vk::SurfaceKHR) -> bool {
    let Some(khr_surface) = context.instance.surface.as_ref() else {
        return false;
    };
    unsafe { khr_surface.get_physical_device_surface_formats(context.physical_device, raw) }
        .is_ok_and(|f| {
            f.iter().any(|f| {
                f.format == vk::Format::B8G8R8A8_UNORM
                    && f.color_space == vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT
            })
        })
}
