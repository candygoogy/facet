use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateMediaType, MFMediaType_Audio,
};

use super::{AUDIO, MediaError, mf, next};

pub(super) fn pcm_for_aac(
    reader: &IMFSourceReader,
    native: &IMFMediaType,
) -> Result<(IMFMediaType, u32, u32), MediaError> {
    // SAFETY: the reader is live, with no pending reads. The types stay on this thread.
    unsafe {
        let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(mf("type"))?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
            .map_err(mf("type"))?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
            .map_err(mf("type"))?;
        reader
            .SetCurrentMediaType(AUDIO, None, &t)
            .map_err(mf("SetCurrentMediaType PCM"))?;
        // Until the first sample, the AAC decoder can assume HE-AAC and report
        // twice the rate and stereo for mono. The caller seeks after this probe.
        if matches!(
            native.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND),
            Ok(1..=24_000)
        ) && native.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFAudioFormat_AAC)
        {
            while let Some((_, None, false)) = next(reader, AUDIO)? {}
        }
        let format = || -> Result<_, MediaError> {
            let pcm = reader
                .GetCurrentMediaType(AUDIO)
                .map_err(mf("GetCurrentMediaType"))?;
            let rate = pcm
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .map_err(mf("sample rate"))?;
            let channels = pcm
                .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .map_err(mf("channels"))?;
            if rate == 0 || channels == 0 {
                return Err(MediaError::Unsupported(
                    "invalid sound rate or channel count",
                ));
            }
            Ok((pcm, rate, channels))
        };
        let (pcm, rate, channels) = format()?;
        let hz = match rate {
            44_100 | 48_000 => rate,
            _ => crate::AUDIO_RATE,
        };
        let count = match channels {
            1 | 2 | 6 => channels,
            _ => crate::AUDIO_CHANNELS,
        };
        if (rate, channels) == (hz, count) {
            return Ok((pcm, rate, channels));
        }
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, hz)
            .map_err(mf("sample rate"))?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, count)
            .map_err(mf("channels"))?;
        reader
            .SetCurrentMediaType(AUDIO, None, &t)
            .map_err(mf("resample trim sound"))?;
        format()
    }
}
