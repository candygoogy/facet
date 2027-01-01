//! Key frame times from a Media Foundation source that has a seek index.

#![expect(
    unsafe_code,
    reason = "the reader returns a raw COM pointer to IMFSeekInfo"
)]

use windows::Win32::Media::MediaFoundation::{
    IMFSeekInfo, IMFSourceReader, MF_SOURCE_READER_MEDIASOURCE,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, Interface};

use crate::timeline::Ticks;

pub(crate) struct KeyFrames(IMFSeekInfo);

impl KeyFrames {
    pub(crate) fn for_reader(reader: &IMFSourceReader) -> Option<Self> {
        // MF_SCRUBBING_SERVICE in mfidl.h and mfuuid.lib.
        const SCRUBBING: GUID = GUID::from_u128(0xdd0ac3d8_40e3_4128_ac48_c0add067b714);
        let mut p = std::ptr::null_mut();
        // SAFETY: ask for the matching IID and take ownership of the returned reference.
        unsafe {
            reader
                .GetServiceForStream(
                    MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                    &SCRUBBING,
                    &IMFSeekInfo::IID,
                    &mut p,
                )
                .ok()?;
            (!p.is_null()).then(|| Self(IMFSeekInfo::from_raw(p)))
        }
    }

    /// The last key frame at or before `time`, and the following one if known.
    /// At a key frame or the end the source can report the same time twice.
    pub(crate) fn around(&self, time: Ticks) -> Option<(Ticks, Option<Ticks>)> {
        let (mut prev, mut next) = (PROPVARIANT::default(), PROPVARIANT::default());
        // SAFETY: GUID_NULL asks for 100 ns units. Both outputs live through the call.
        unsafe {
            self.0.GetNearestKeyFrames(
                &GUID::zeroed(),
                &PROPVARIANT::from(time),
                &mut prev,
                &mut next,
            )
        }
        .ok()?;
        let prev = Ticks::try_from(&prev)
            .ok()
            .filter(|t| (0..=time).contains(t))?;
        let next = Ticks::try_from(&next).ok().filter(|&t| t > time);
        Some((prev, next))
    }
}
