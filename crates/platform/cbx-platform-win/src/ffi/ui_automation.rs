//! Read-only Windows UI Automation bounds for screenshot snapping.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cbx_model::ScreenRect;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, TreeScope_Children, UIA_BoundingRectanglePropertyId,
    UIA_IsOffscreenPropertyId,
};

const PROVIDER_TIMEOUT_MS: u32 = 80;
const SCAN_BUDGET: Duration = Duration::from_millis(180);
const MAX_NODES_PER_WINDOW: usize = 64;
const MAX_DEPTH: u8 = 5;

struct ComApartment;

impl ComApartment {
    fn enter() -> Option<Self> {
        // SAFETY: Initializes COM on this worker thread. Drop balances a successful call.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .ok()?;
        Some(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: This guard stays on the worker thread that successfully initialized COM.
        unsafe { CoUninitialize() };
    }
}

/// Visits external HWNDs in priority order. A slow or inaccessible provider leaves its parent
/// window available for snapping. No text, element names, or other content are requested.
pub(crate) fn element_rects_for_windows(handles: &[usize]) -> Option<Vec<Vec<ScreenRect>>> {
    let _apartment = ComApartment::enter()?;
    let deadline = Instant::now() + SCAN_BUDGET;
    // SAFETY: The UIA client, cache, and elements stay inside the current COM apartment. UIA
    // validates each HWND and reads only geometry and visibility from external providers.
    unsafe {
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        automation.SetConnectionTimeout(PROVIDER_TIMEOUT_MS).ok()?;
        automation.SetTransactionTimeout(PROVIDER_TIMEOUT_MS).ok()?;
        let control_view = automation.ControlViewCondition().ok()?;
        let cache = automation.CreateCacheRequest().ok()?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
        cache.AddProperty(UIA_IsOffscreenPropertyId).ok()?;

        let mut results = Vec::new();
        for &raw in handles {
            if Instant::now() >= deadline {
                break;
            }
            let mut rects = Vec::new();
            if let Ok(root) = automation.ElementFromHandle(HWND(raw as *mut _)) {
                let mut queue = VecDeque::from([(root, 0)]);
                let mut nodes_left = MAX_NODES_PER_WINDOW;
                while let Some((parent, depth)) = queue.pop_front() {
                    if nodes_left == 0 || Instant::now() >= deadline {
                        break;
                    }
                    let Ok(children) =
                        parent.FindAllBuildCache(TreeScope_Children, &control_view, &cache)
                    else {
                        continue;
                    };
                    let count = children.Length().unwrap_or_default().max(0) as usize;
                    let count = count.min(nodes_left);
                    nodes_left -= count;
                    for index in 0..count as i32 {
                        let Ok(child) = children.GetElement(index) else {
                            continue;
                        };
                        if child
                            .CachedIsOffscreen()
                            .map_or(true, |value| value.as_bool())
                        {
                            continue;
                        }
                        if let Ok(rect) = child.CachedBoundingRectangle() {
                            rects.push((rect.left, rect.top, rect.right, rect.bottom));
                        }
                        if depth + 1 < MAX_DEPTH {
                            queue.push_back((child, depth + 1));
                        }
                    }
                }
            }
            results.push(rects);
        }
        Some(results)
    }
}
