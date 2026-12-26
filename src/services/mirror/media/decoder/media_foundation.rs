//! Windows Media Foundation 原生解码后端。

use super::{mf_layout::MfLayout, DecodedYuvFrame, VideoCodec};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFTransform, MFVideoArea, MFVideoFormat_IYUV, MFVideoFormat_NV12,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
};

pub struct WindowsMfDecoder {
    transform: IMFTransform,
    /// 输入尚未给出参数集时 MFT 可能只提供占位类型，此时不可按旧尺寸读取输出。
    layout: Option<MfLayout>,
}

unsafe impl Send for WindowsMfDecoder {}

/// 参照 Microsoft Learn 的 MF_MT_MINIMUM_DISPLAY_APERTURE 和 MF_MT_DEFAULT_STRIDE。
/// IMFMediaBuffer::Lock 读取连续表示，按媒体类型给出的默认行距解释。
fn output_layout(media: &IMFMediaType, nv12: bool) -> Option<MfLayout> {
    let size = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    let stride = unsafe { media.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok();
    let areas = [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE]
        .into_iter()
        .filter_map(|key| {
            let mut bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
            let mut len = 0;
            unsafe { media.GetBlob(&key, &mut bytes, Some(&mut len)) }.ok()?;
            if len as usize != bytes.len() {
                return None;
            }
            // MFVideoArea 只有整数成员，字节数组不保证结构体对齐。小数起点向内取整。
            let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
            let dx = i32::from(area.OffsetX.fract != 0);
            let dy = i32::from(area.OffsetY.fract != 0);
            Some([
                i32::from(area.OffsetX.value) + dx,
                i32::from(area.OffsetY.value) + dy,
                area.Area.cx.checked_sub(dx)?,
                area.Area.cy.checked_sub(dy)?,
            ])
        });
    MfLayout::new(
        (size >> 32) as u32,
        size as u32,
        stride.map(|s| s as i32),
        nv12,
        areas,
    )
}

/// 仅在锁有效期间借用解码缓冲区，空指针或残帧也必须释放成功取得的锁。
fn copy_sample(sample: &IMFSample, layout: &MfLayout) -> Option<DecodedYuvFrame> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let mut ptr = std::ptr::null_mut();
    let mut len = 0;
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)) }.ok()?;
    let frame = if !ptr.is_null() && len >= layout.buffer_size() {
        let bytes = unsafe { std::slice::from_raw_parts(ptr, layout.buffer_size() as usize) };
        layout.copy_frame(bytes)
    } else {
        None
    };
    let _ = unsafe { buffer.Unlock() };
    frame
}

impl WindowsMfDecoder {
    pub fn new(codec: VideoCodec) -> Option<Self> {
        use windows::core::GUID;
        use windows::Win32::Media::MediaFoundation::{
            CLSID_MSH264DecoderMFT, MFCreateMediaType, MFMediaType_Video, MFStartup,
            MFVideoFormat_H264, MFVideoFormat_HEVC, MFSTARTUP_NOSOCKET,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MF_API_VERSION,
            MF_MT_MAJOR_TYPE,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
        };

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup((2 << 16) | MF_API_VERSION, MFSTARTUP_NOSOCKET).ok()?;

            // HEVC 解码器 CLSID_CMSH265DecoderMFT：{420A51A3-D605-430C-B4FC-45274FA6C562}
            const CLSID_CMSH265_DECODER_MFT: GUID =
                GUID::from_u128(0x420a51a3_d605_430c_b4fc_45274fa6c562);
            // 低延迟模式属性 CODECAPI_AVLowLatencyMode：{9C27891A-ED7A-40E1-88E8-B22727A024EE}
            const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
                GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);

            let clsid = match codec {
                VideoCodec::H264 => CLSID_MSH264DecoderMFT,
                VideoCodec::Hevc => CLSID_CMSH265_DECODER_MFT,
            };

            let transform: IMFTransform =
                CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER).ok()?;

            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
            }

            let input_type: IMFMediaType = MFCreateMediaType().ok()?;
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .ok()?;
            let subtype = match codec {
                VideoCodec::H264 => MFVideoFormat_H264,
                VideoCodec::Hevc => MFVideoFormat_HEVC,
            };
            input_type.SetGUID(&MF_MT_SUBTYPE, &subtype).ok()?;
            transform.SetInputType(0, &input_type, 0).ok()?;

            let mut dec = Self {
                transform,
                layout: None,
            };
            dec.negotiate_output_type()?;
            let _ = dec
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Some(dec)
        }
    }

    unsafe fn negotiate_output_type(&mut self) -> Option<()> {
        self.layout = None;
        let mut idx = 0u32;
        while let Ok(out_type) = unsafe { self.transform.GetOutputAvailableType(0, idx) } {
            idx += 1;
            let Ok(sub) = (unsafe { out_type.GetGUID(&MF_MT_SUBTYPE) }) else {
                continue;
            };
            if (sub == MFVideoFormat_IYUV || sub == MFVideoFormat_NV12)
                && unsafe { self.transform.SetOutputType(0, &out_type, 0) }.is_ok()
            {
                let current = unsafe { self.transform.GetOutputCurrentType(0) }.unwrap_or(out_type);
                self.layout = output_layout(&current, sub == MFVideoFormat_NV12);
                return Some(());
            }
        }
        None
    }

    pub fn decode(&mut self, annex_b: &[u8], out: &mut Vec<DecodedYuvFrame>) -> bool {
        self.decode_opts(annex_b, true, out)
    }

    pub fn decode_opts(
        &mut self,
        annex_b: &[u8],
        emit_yuv: bool,
        out: &mut Vec<DecodedYuvFrame>,
    ) -> bool {
        use std::mem::ManuallyDrop;
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MFT_OUTPUT_DATA_BUFFER,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT,
            MF_E_TRANSFORM_STREAM_CHANGE,
        };

        if annex_b.is_empty() {
            return true;
        }
        unsafe {
            let Ok(len) = u32::try_from(annex_b.len()) else {
                return false;
            };
            let Ok(in_buf) = MFCreateMemoryBuffer(len) else {
                return false;
            };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            if in_buf.Lock(&mut ptr, None, None).is_err() {
                return false;
            }
            if ptr.is_null() {
                let _ = in_buf.Unlock();
                return false;
            }
            std::ptr::copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
            if in_buf.Unlock().is_err() || in_buf.SetCurrentLength(len).is_err() {
                return false;
            }
            let Ok(in_sample) = MFCreateSample() else {
                return false;
            };
            let _ = in_sample.AddBuffer(&in_buf);
            if self.transform.ProcessInput(0, &in_sample, 0).is_err() {
                return false;
            }

            loop {
                let Ok(stream_info) = self.transform.GetOutputStreamInfo(0) else {
                    break;
                };
                let provides_samples =
                    (stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;

                let out_sample = if !provides_samples {
                    let alloc_size = stream_info
                        .cbSize
                        .max(self.layout.as_ref().map_or(0, MfLayout::buffer_size));
                    let Ok(buf) = MFCreateMemoryBuffer(alloc_size) else {
                        break;
                    };
                    let Ok(samp) = MFCreateSample() else {
                        break;
                    };
                    let _ = samp.AddBuffer(&buf);
                    Some(samp)
                } else {
                    None
                };

                let mut output_buffer = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(out_sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self
                    .transform
                    .ProcessOutput(0, &mut output_buffer, &mut status);

                let sample_opt = ManuallyDrop::take(&mut output_buffer[0].pSample);
                let _events_opt = ManuallyDrop::take(&mut output_buffer[0].pEvents);

                if let Err(err) = res {
                    if err.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                        if self.negotiate_output_type().is_none() {
                            return false;
                        }
                        continue;
                    }
                    if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                        break;
                    }
                    break;
                }

                if let Some(sample) = sample_opt.filter(|_| emit_yuv) {
                    let Some(layout) = &self.layout else {
                        return false;
                    };
                    let Some(frame) = copy_sample(&sample, layout) else {
                        return false;
                    };
                    out.push(frame);
                }
            }
            true
        }
    }
}
