//! Background playback of in-memory feedback cues through AVFAudio.

use std::ffi::{c_char, c_void};
use std::num::NonZeroUsize;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use cbx_model::SoundCue;
use cbx_platform_shared::{sound_cue_wav_bytes, try_acquire_global_audio_cue_slot};

use super::appkit::{DispatchQueueOpaque, dispatch_async_f};
use super::objc::{
    AutoreleasePool, msg_bool0, msg_ptr0, msg_ptr2_ptr, msg_void1_f64, sel, slice_to_nsdata,
};

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {
    #[link_name = "OBJC_CLASS_$_AVAudioPlayer"]
    static AV_AUDIO_PLAYER_CLASS: u8;
}

unsafe extern "C" {
    fn dispatch_queue_create(
        label: *const c_char,
        attr: *const c_void,
    ) -> *const DispatchQueueOpaque;
}

fn dispatch_cue<F: FnOnce() + Send + 'static>(work: F) {
    static QUEUE: OnceLock<Option<NonZeroUsize>> = OnceLock::new();

    unsafe extern "C" fn run<F: FnOnce()>(context: *mut c_void) {
        // SAFETY: The matching dispatch call transfers a unique Box<F> to this callback once.
        let work = unsafe { Box::from_raw(context.cast::<F>()) };
        work();
    }

    let Some(queue) = *QUEUE.get_or_init(|| {
        // SAFETY: A null attribute creates a serial queue. The process owns the queue for its lifetime.
        let queue = unsafe { dispatch_queue_create(c"dev.clipboardx.audio".as_ptr(), null()) };
        NonZeroUsize::new(queue as usize)
    }) else {
        return;
    };
    let context = Box::into_raw(Box::new(work)).cast();
    // SAFETY: The retained queue outlives this dispatch, and its callback owns the unique context.
    unsafe { dispatch_async_f(queue.get() as *const DispatchQueueOpaque, context, run::<F>) };
}

pub(crate) fn play_sound_cue(cue: SoundCue) {
    if try_acquire_global_audio_cue_slot() {
        dispatch_cue(move || play_on_audio_queue(cue));
    }
}

fn play_on_audio_queue(cue: SoundCue) {
    static COPY_PLAYER: OnceLock<usize> = OnceLock::new();
    static PASTE_PLAYER: OnceLock<usize> = OnceLock::new();

    let _pool = AutoreleasePool::new();
    let slot = match cue {
        SoundCue::CopyCaptured => &COPY_PLAYER,
        SoundCue::PasteDispatched => &PASTE_PLAYER,
    };
    let player_address = *slot.get_or_init(|| {
        // SAFETY: The class symbol is linked from AVFAudio. The initializer retains its audio data
        // and returns an owned player, used only on this serial queue for the process lifetime.
        unsafe {
            let Some(data) = slice_to_nsdata(sound_cue_wav_bytes(cue)) else {
                return 0;
            };
            let class = (&raw const AV_AUDIO_PLAYER_CLASS).cast_mut().cast();
            let raw = msg_ptr0(class, sel(c"alloc"));
            msg_ptr2_ptr(
                raw,
                sel(c"initWithData:error:"),
                data.cast_const(),
                null_mut(),
            ) as usize
        }
    });
    if player_address == 0 {
        return;
    }
    let player = player_address as *mut c_void;
    // SAFETY: The retained player is accessed exclusively on the audio queue, including initial
    // playback, which can synchronously prepare the output path before returning.
    unsafe {
        msg_void1_f64(player, sel(c"setCurrentTime:"), 0.0);
        let _ = msg_bool0(player, sel(c"play"));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::dispatch_cue;

    #[test]
    fn cue_runs_off_the_calling_thread() -> Result<(), mpsc::RecvTimeoutError> {
        let calling_thread = thread::current().id();
        let (tx, rx) = mpsc::channel();
        dispatch_cue(move || {
            let _ = tx.send(thread::current().id());
        });
        let playback_thread = rx.recv_timeout(Duration::from_secs(2))?;
        assert_ne!(playback_thread, calling_thread);
        Ok(())
    }
}
