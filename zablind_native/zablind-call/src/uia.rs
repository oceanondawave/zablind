use std::cell::RefCell;
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationLegacyIAccessiblePattern, IUIAutomationTogglePattern,
    TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ControlTypePropertyId,
    UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_TextControlTypeId,
    UIA_TogglePatternId,
};

pub const CTRL_BUTTON: i32 = UIA_ButtonControlTypeId.0;
pub const CTRL_CHECKBOX: i32 = UIA_CheckBoxControlTypeId.0;
pub const CTRL_TEXT: i32 = UIA_TextControlTypeId.0;

#[derive(Clone, Debug)]
pub struct UiaElem {
    pub rect: RECT,
    pub control_type: i32,
    pub name: String,
    pub auto_id: String,
    pub toggle_state: Option<i32>,
    pub legacy_state: Option<u32>,
}

impl UiaElem {
    pub fn center_point(&self) -> Option<(i32, i32)> {
        if self.rect.right > self.rect.left && self.rect.bottom > self.rect.top {
            Some((
                (self.rect.left + self.rect.right) / 2,
                (self.rect.top + self.rect.bottom) / 2,
            ))
        } else {
            None
        }
    }

    pub fn checkbox_is_on(&self) -> Option<bool> {
        if let Some(ts) = self.toggle_state {
            return Some(ts == 1);
        }
        if let Some(ls) = self.legacy_state {
            // STATE_SYSTEM_CHECKED (0x10) | STATE_SYSTEM_PRESSED (0x08)
            return Some((ls & 0x10) != 0 || (ls & 0x08) != 0);
        }
        let combined = format!("{} {}", self.name.to_lowercase(), self.auto_id.to_lowercase());
        if combined.trim().is_empty() {
            return None;
        }
        let off_kw = ["tắt", "bật mic", "bật cam", "unmute", "turn on", "off", "muted", "disabled"];
        if off_kw.iter().any(|k| combined.contains(k)) {
            return Some(false);
        }
        let on_kw = ["bật", "tắt mic", "tắt cam", "mute", "turn off", "on", "active", "enabled"];
        if on_kw.iter().any(|k| combined.contains(k)) {
            return Some(true);
        }
        None
    }
}

thread_local! {
    static TLS_UIA: RefCell<Option<IUIAutomation>> = const { RefCell::new(None) };
}

fn with_uia<T, F: FnOnce(&IUIAutomation) -> Option<T>>(f: F) -> Option<T> {
    TLS_UIA.with(|cell| {
        if cell.borrow().is_none() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                if let Ok(auto) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                    *cell.borrow_mut() = Some(auto);
                }
            }
        }
        let borrow = cell.borrow();
        let auto = borrow.as_ref()?;
        f(auto)
    })
}

pub fn init_uia_on_thread() -> bool {
    with_uia(|_| Some(())).is_some()
}

pub fn get_window_rect_uia(hwnd: HWND) -> Option<RECT> {
    with_uia(|auto| unsafe {
        let root = auto.ElementFromHandle(hwnd).ok()?;
        let r = root.CurrentBoundingRectangle().ok()?;
        if r.right > r.left && r.bottom > r.top {
            Some(r)
        } else {
            None
        }
    })
}

fn read_elem_cached(el: &IUIAutomationElement, include_patterns: bool) -> UiaElem {
    unsafe {
        let control_type = el.CachedControlType().map(|c| c.0).unwrap_or(0);
        let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
        let auto_id = el.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default();
        let rect = el.CachedBoundingRectangle().unwrap_or_default();

        let mut toggle_state = None;
        let mut legacy_state = None;
        if include_patterns {
            if let Ok(pat) = el.GetCachedPattern(UIA_TogglePatternId) {
                if let Ok(tp) = pat.cast::<IUIAutomationTogglePattern>() {
                    if let Ok(st) = tp.CachedToggleState() {
                        toggle_state = Some(st.0);
                    }
                }
            }
            if let Ok(pat) = el.GetCachedPattern(UIA_LegacyIAccessiblePatternId) {
                if let Ok(lp) = pat.cast::<IUIAutomationLegacyIAccessiblePattern>() {
                    if let Ok(st) = lp.CachedState() {
                        legacy_state = Some(st);
                    }
                }
            }
        }

        UiaElem {
            rect,
            control_type,
            name,
            auto_id,
            toggle_state,
            legacy_state,
        }
    }
}

fn make_ctrl_cond(auto: &IUIAutomation, ctrl_id: i32) -> Option<IUIAutomationCondition> {
    unsafe {
        let v = VARIANT::from(ctrl_id);
        auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &v).ok()
    }
}

fn add_common_cache_props(cache: &IUIAutomationCacheRequest, include_patterns: bool) {
    unsafe {
        let _ = cache.AddProperty(UIA_ControlTypePropertyId);
        let _ = cache.AddProperty(UIA_NamePropertyId);
        let _ = cache.AddProperty(UIA_AutomationIdPropertyId);
        let _ = cache.AddProperty(UIA_BoundingRectanglePropertyId);
        if include_patterns {
            let _ = cache.AddPattern(UIA_TogglePatternId);
            let _ = cache.AddPattern(UIA_LegacyIAccessiblePatternId);
        }
    }
}

fn run_query(
    hwnd: HWND,
    build_cond: impl FnOnce(&IUIAutomation) -> Option<IUIAutomationCondition>,
    include_patterns: bool,
) -> Option<(RECT, Vec<UiaElem>)> {
    with_uia(|auto| unsafe {
        let root = auto.ElementFromHandle(hwnd).ok()?;
        let root_rect = root.CurrentBoundingRectangle().unwrap_or_default();
        let cond = build_cond(auto)?;
        let cache = auto.CreateCacheRequest().ok()?;
        add_common_cache_props(&cache, include_patterns);
        let arr = root
            .FindAllBuildCache(TreeScope_Descendants, &cond, &cache)
            .ok()?;
        let len = arr.Length().unwrap_or(0);
        let mut out = Vec::with_capacity(len.max(0) as usize);
        for i in 0..len {
            if let Ok(el) = arr.GetElement(i) {
                out.push(read_elem_cached(&el, include_patterns));
            }
        }
        Some((root_rect, out))
    })
}

pub fn query_interactive_elements(hwnd: HWND) -> Option<(RECT, Vec<UiaElem>)> {
    run_query(
        hwnd,
        |auto| unsafe {
            let c1 = make_ctrl_cond(auto, CTRL_BUTTON)?;
            let c2 = make_ctrl_cond(auto, CTRL_CHECKBOX)?;
            auto.CreateOrCondition(&c1, &c2).ok()
        },
        true,
    )
}

pub fn query_all_ui_elements(hwnd: HWND) -> Option<(RECT, Vec<UiaElem>)> {
    run_query(
        hwnd,
        |auto| unsafe {
            let c1 = make_ctrl_cond(auto, CTRL_BUTTON)?;
            let c2 = make_ctrl_cond(auto, CTRL_CHECKBOX)?;
            let c3 = make_ctrl_cond(auto, CTRL_TEXT)?;
            let c12 = auto.CreateOrCondition(&c1, &c2).ok()?;
            auto.CreateOrCondition(&c12, &c3).ok()
        },
        false,
    )
}

pub fn query_true_all_elements(hwnd: HWND) -> Option<(RECT, Vec<UiaElem>)> {
    run_query(
        hwnd,
        |auto| unsafe { auto.CreateTrueCondition().ok() },
        false,
    )
}

/// Fallback when click_point cannot run or no point: find element near target rect and Toggle/Invoke it.
pub fn toggle_or_invoke_at_rect(hwnd: HWND, target: &RECT) -> bool {
    with_uia(|auto| unsafe {
        let root = auto.ElementFromHandle(hwnd).ok()?;
        let c1 = make_ctrl_cond(auto, CTRL_BUTTON)?;
        let c2 = make_ctrl_cond(auto, CTRL_CHECKBOX)?;
        let cond = auto.CreateOrCondition(&c1, &c2).ok()?;
        let cache = auto.CreateCacheRequest().ok()?;
        let _ = cache.AddProperty(UIA_BoundingRectanglePropertyId);
        let arr = root
            .FindAllBuildCache(TreeScope_Descendants, &cond, &cache)
            .ok()?;
        let len = arr.Length().unwrap_or(0);
        for i in 0..len {
            if let Ok(el) = arr.GetElement(i) {
                if let Ok(r) = el.CachedBoundingRectangle() {
                    if (r.left - target.left).abs() <= 4
                        && (r.top - target.top).abs() <= 4
                        && (r.right - target.right).abs() <= 4
                        && (r.bottom - target.bottom).abs() <= 4
                    {
                        if let Ok(pat) = el.GetCurrentPattern(UIA_TogglePatternId) {
                            if let Ok(tp) = pat.cast::<IUIAutomationTogglePattern>() {
                                if tp.Toggle().is_ok() {
                                    return Some(true);
                                }
                            }
                        }
                        if let Ok(pat) = el.GetCurrentPattern(UIA_LegacyIAccessiblePatternId) {
                            if let Ok(lp) = pat.cast::<IUIAutomationLegacyIAccessiblePattern>() {
                                if lp.DoDefaultAction().is_ok() {
                                    return Some(true);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    })
    .unwrap_or(false)
}
