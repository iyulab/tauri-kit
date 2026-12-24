//! Items of the app's own in the web view's context menu: for selected text, a link, and the page
//! itself.
//!
//! A page that wants its own context menu entry has to replace the whole menu — and with it copy,
//! paste, spelling and the platform's other entries. The web view's own menu is the one to extend:
//! WebView2 raises `ContextMenuRequested` with the menu's items and what was right-clicked, and on
//! macOS a web view is an `NSView` that is handed its menu in `willOpenMenu:withEvent:` before it
//! shows. [`add_item`] puts one item at the top of the menu for a [`Target`], and calls the app with
//! what was right-clicked when the person picks it. Items stand in the order they were added.
//!
//! On macOS the framework's web view class does not take a menu hook, so the method is added to that
//! class at run time (once; the web view's own implementation still runs first). What was right-clicked
//! is told from the entries the web view put in its menu, and the selected text is read from the page
//! when the item is picked. The menu does not say where a link goes, so the address is read from the page
//! at the point of the click, as the menu opens. A link inside a frame of another site cannot be read
//! that way: picking the item then hands over an empty address and does what the web view's own "Open Link
//! in New Window" does, so the link still opens, through the app's new-window handler. Other platforms: not
//! supported.

/// Which menu an item goes in — what was right-clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// Selected text, in the page or in a field.
    Selection,
    /// A link, whether or not text is selected too.
    Link,
    /// The page itself: no selection, link, picture, video or field to type in.
    Page,
}

/// What was right-clicked when the person picked the item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    /// For [`Target::Selection`], the selected text as the page has it. Empty for the others.
    pub selection: String,
    /// For [`Target::Link`], the address the link goes to. Empty for the others, and for a link inside a
    /// frame of another site on macOS: the web view asks for a new window with that link right after this.
    pub link: String,
}

/// Adds an item labelled `label()` — read each time the menu opens, so it follows the app's language;
/// `None` leaves the item out this time — to the context menu the web view shows for `target`, and calls
/// `on_pick` when the person picks it. Items of one web view stand in the order they were added.
#[cfg(windows)]
pub fn add_item(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    target: Target,
    label: impl Fn() -> Option<String> + 'static,
    on_pick: impl Fn(Picked) + 'static,
) -> windows_core::Result<()> {
    use std::cell::RefCell;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::rc::Rc;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2ContextMenuItemCollection, ICoreWebView2ContextMenuTarget,
        ICoreWebView2Environment9, ICoreWebView2_11, ICoreWebView2_2,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND,
        COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE,
    };
    use webview2_com::{
        take_pwstr, ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    };
    use windows_core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR};

    thread_local! {
        // The items this crate put in the menu that is opening, by command id.
        static OWN: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    /// What was right-clicked, when it is `target`.
    fn matched(
        found: &ICoreWebView2ContextMenuTarget,
        target: Target,
    ) -> windows_core::Result<Option<Picked>> {
        let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
        let (mut selected, mut link, mut editable) =
            (BOOL::default(), BOOL::default(), BOOL::default());
        // SAFETY: COM calls on the target the event handed over; every string is freed by `take_pwstr`.
        unsafe {
            found.Kind(&mut kind)?;
            found.HasSelection(&mut selected)?;
            found.HasLinkUri(&mut link)?;
            found.IsEditable(&mut editable)?;
        }
        let (selected, link, editable) = (selected.as_bool(), link.as_bool(), editable.as_bool());
        let mut picked = Picked::default();
        let here = match target {
            Target::Selection => selected,
            Target::Link => link,
            Target::Page => {
                kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE
                    && !selected
                    && !link
                    && !editable
            }
        };
        if !here {
            return Ok(None);
        }
        let mut text = PWSTR::null();
        match target {
            Target::Selection => {
                unsafe { found.SelectionText(&mut text)? };
                picked.selection = take_pwstr(text);
            }
            Target::Link => {
                unsafe { found.LinkUri(&mut text)? };
                picked.link = take_pwstr(text);
            }
            Target::Page => {}
        }
        Ok(Some(picked))
    }

    /// Where the next item goes: under those this crate already put at the top of this menu.
    fn next_index(items: &ICoreWebView2ContextMenuItemCollection) -> windows_core::Result<u32> {
        let mut count = 0u32;
        unsafe { items.Count(&mut count)? };
        let mut at = 0;
        while at < count {
            let mut id = 0i32;
            unsafe { items.GetValueAtIndex(at)?.CommandId(&mut id)? };
            if !OWN.with(|own| own.borrow().contains(&id)) {
                break;
            }
            at += 1;
        }
        if at == 0 {
            OWN.with(|own| own.borrow_mut().clear());
        }
        Ok(at)
    }

    // SAFETY: COM calls on the web view the caller holds, on its thread.
    let core = unsafe { controller.CoreWebView2()? };
    let environment: ICoreWebView2Environment9 =
        unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? }.cast()?;
    let core: ICoreWebView2_11 = core.cast()?;
    let on_pick = Rc::new(on_pick);
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let Some(picked) = matched(unsafe { &args.ContextMenuTarget()? }, target)? else {
            return Ok(());
        };
        let Some(title) = label() else { return Ok(()) };
        let title = HSTRING::from(title);
        let item = unsafe {
            environment.CreateContextMenuItem(
                PCWSTR(title.as_ptr()),
                None,
                COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
            )?
        };
        let on_pick = on_pick.clone();
        let selected = CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
            let picked = picked.clone();
            let _ = catch_unwind(AssertUnwindSafe(|| on_pick(picked)));
            Ok(())
        }));
        let (mut token, mut id) = (0i64, 0i32);
        unsafe {
            item.add_CustomItemSelected(&selected, &mut token)?;
            item.CommandId(&mut id)?;
            let items = args.MenuItems()?;
            let at = next_index(&items)?;
            items.InsertValueAtIndex(at, &item)?;
        }
        OWN.with(|own| own.borrow_mut().push(id));
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { core.add_ContextMenuRequested(&handler, &mut token)? };
    Ok(())
}

/// Adds an item labelled `label()` — read each time the menu opens, so it follows the app's language;
/// `None` leaves the item out this time — to the context menu the web view shows for `target`, and calls
/// `on_pick` when the person picks it. Items of one web view stand in the order they were added. Call on
/// the main thread.
#[cfg(target_os = "macos")]
pub fn add_item(
    webview: &objc2_web_kit::WKWebView,
    target: Target,
    label: impl Fn() -> Option<String> + 'static,
    on_pick: impl Fn(Picked) + 'static,
) -> Result<(), Unsupported> {
    mac::add(webview, target, Box::new(label), std::rc::Rc::new(on_pick))
}

/// The context menu of this web view cannot be extended: its class already has a menu hook this
/// crate did not add.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported;

#[cfg(target_os = "macos")]
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the web view's class already has a context menu hook of its own")
    }
}

#[cfg(target_os = "macos")]
impl std::error::Error for Unsupported {}

/// An entry of the menu the web view opened: its identifier, and whether it can be picked.
#[cfg(any(target_os = "macos", test))]
type MenuEntry<'a> = (&'a str, bool);

/// Whether a menu the web view opened is the one for `target`. Selected text puts a Copy entry there that can be picked
/// (a field without a selection has one that cannot), a link an Open Link entry.
#[cfg(any(target_os = "macos", test))]
fn is_menu_for(target: Target, entries: &[MenuEntry]) -> bool {
    let any = |test: fn(&MenuEntry) -> bool| entries.iter().any(test);
    match target {
        Target::Selection => any(|(id, enabled)| *id == "WKMenuItemIdentifierCopy" && *enabled),
        Target::Link => any(|(id, _)| id.starts_with("WKMenuItemIdentifierOpenLink")),
        Target::Page => is_page_menu(entries.iter().map(|(id, _)| *id)),
    }
}

/// Whether a menu the web view opened is the one for the page itself: it has the page's Reload entry,
/// and none that a selection (Copy), a link, a picture, a video or a field to type in (Paste) adds.
#[cfg(any(target_os = "macos", test))]
fn is_page_menu<'a>(identifiers: impl IntoIterator<Item = &'a str>) -> bool {
    let mut reload = false;
    for id in identifiers {
        if id == "WKMenuItemIdentifierReload" {
            reload = true;
        } else if id == "WKMenuItemIdentifierCopy"
            || id == "WKMenuItemIdentifierPaste"
            || id.starts_with("WKMenuItemIdentifierOpenLink")
            || id.starts_with("WKMenuItemIdentifierOpenImage")
            || id.starts_with("WKMenuItemIdentifierDownloadImage")
            || id.starts_with("WKMenuItemIdentifierCopyImage")
            || id.contains("Media")
        {
            return false;
        }
    }
    reload
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{is_menu_for, Picked, Target, Unsupported};
    use block2::RcBlock;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{
        define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly,
    };
    use objc2_app_kit::{
        NSApplication, NSEvent, NSMenu, NSMenuItem, NSUserInterfaceItemIdentification,
    };
    use objc2_foundation::{NSError, NSObject, NSPoint, NSString};
    use objc2_web_kit::{WKContentWorld, WKWebView};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    type OnPick = Rc<dyn Fn(Picked)>;

    struct Item {
        target: Target,
        label: Box<dyn Fn() -> Option<String>>,
        on_pick: OnPick,
        sender: Retained<MenuTarget>,
    }

    /// The link under the click, read from the page while the menu is open. The answer and the pick come in either
    /// order; whichever is second goes on.
    #[derive(Default)]
    struct Link {
        /// `Some(None)`: the page was read and there is no address to be had (a frame of another site).
        read: Option<Option<String>>,
        waiting: Option<OnPick>,
        /// The web view's own entry that opens the link, for when the address cannot be read.
        open: Option<Retained<NSMenuItem>>,
    }

    struct Entry {
        webview: Weak<WKWebView>,
        items: Vec<Item>,
        link: Rc<RefCell<Link>>,
    }

    thread_local! {
        // By the web view's address; the weak reference tells a live web view from a later one at the same address.
        static ENTRIES: RefCell<HashMap<usize, Entry>> = RefCell::new(HashMap::new());
        // The classes the menu hook was added to (a framework may use more than one web view class).
        static HOOKED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) struct TargetIvars {
        key: usize,
        index: usize,
    }

    define_class!(
        // The menu item's target: an item keeps its target weakly, so the entry holds it.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "TauriKitContextMenuTarget"]
        #[ivars = TargetIvars]
        pub(super) struct MenuTarget;

        impl MenuTarget {
            #[unsafe(method(pick:))]
            fn pick(&self, _sender: Option<&AnyObject>) {
                picked(self.ivars().key, self.ivars().index);
            }
        }
    );

    pub(super) fn add(
        webview: &WKWebView,
        target: Target,
        label: Box<dyn Fn() -> Option<String>>,
        on_pick: OnPick,
    ) -> Result<(), Unsupported> {
        let mtm = MainThreadMarker::new().expect("a context menu item is added on the main thread");
        hook(webview.class())?;
        let key = webview as *const WKWebView as usize;
        ENTRIES.with(|entries| {
            let mut entries = entries.borrow_mut();
            // A later web view at the address of one that is gone starts over.
            let stale = entries.get(&key).is_some_and(|entry| {
                entry
                    .webview
                    .load()
                    .is_none_or(|live| !std::ptr::eq(&*live, webview))
            });
            if stale {
                entries.remove(&key);
            }
            let entry = entries.entry(key).or_insert_with(|| Entry {
                webview: Weak::from(webview),
                items: Vec::new(),
                link: Rc::default(),
            });
            let sender = MenuTarget::alloc(mtm).set_ivars(TargetIvars {
                key,
                index: entry.items.len(),
            });
            // SAFETY: NSObject's designated initializer on a freshly allocated instance.
            let sender: Retained<MenuTarget> = unsafe { msg_send![super(sender), init] };
            entry.items.push(Item {
                target,
                label,
                on_pick,
                sender,
            });
        });
        Ok(())
    }

    // TODO(upstream: tauri-apps/wry#1919 — wry has no context menu hook for its macOS web view; with one, this method is no longer added at run time)
    /// Adds `willOpenMenu:withEvent:` to the web view's class, once. A class that already has its own
    /// (one this crate did not add) is left alone.
    fn hook(class: &AnyClass) -> Result<(), Unsupported> {
        let address = class as *const AnyClass as usize;
        if HOOKED.with(|hooked| hooked.borrow().contains(&address)) {
            return Ok(());
        }
        let selector = sel!(willOpenMenu:withEvent:);
        // SAFETY: the implementation has the method's signature (self, _cmd, NSMenu *, NSEvent *) -> void,
        // and the type encoding says so; adding a method the class does not define is what the runtime is for.
        let added = unsafe {
            objc2::ffi::class_addMethod(
                class as *const AnyClass as *mut AnyClass,
                selector,
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(&WKWebView, Sel, &NSMenu, &NSEvent),
                    Imp,
                >(will_open_menu),
                c"v@:@@".as_ptr(),
            )
        };
        if !added.as_bool() {
            return Err(Unsupported);
        }
        HOOKED.with(|hooked| hooked.borrow_mut().push(address));
        Ok(())
    }

    unsafe extern "C-unwind" fn will_open_menu(
        this: &WKWebView,
        _cmd: Sel,
        menu: &NSMenu,
        event: &NSEvent,
    ) {
        // The web view's own menu work first (it fills the menu).
        // SAFETY: WKWebView implements willOpenMenu:withEvent:; dispatch starts at that class.
        unsafe { msg_send![super(this, WKWebView::class()), willOpenMenu: menu, withEvent: event] }
        let own: Vec<(String, bool, Retained<NSMenuItem>)> = menu
            .itemArray()
            .iter()
            .filter_map(|item| Some((item.identifier()?.to_string(), item.isEnabled(), item)))
            .collect();
        let entries: Vec<(&str, bool)> = own.iter().map(|(id, on, _)| (id.as_str(), *on)).collect();
        let key = this as *const WKWebView as usize;
        let (items, link) = ENTRIES.with(|all| {
            let mut all = all.borrow_mut();
            let Some(entry) = all.get_mut(&key) else {
                return (Vec::new(), None);
            };
            match entry.webview.load() {
                Some(live) if std::ptr::eq(&*live, this) => {}
                _ => return (Vec::new(), None),
            }
            let shown: Vec<&Item> = entry
                .items
                .iter()
                .filter(|item| is_menu_for(item.target, &entries))
                .collect();
            let link = shown
                .iter()
                .any(|item| item.target == Target::Link)
                .then(|| {
                    // A new menu, a new answer: one still on its way for the menu before belongs to that one.
                    let link = Rc::new(RefCell::new(Link {
                        open: own
                            .iter()
                            .find(|(id, ..)| id == "WKMenuItemIdentifierOpenLinkInNewWindow")
                            .map(|(.., item)| item.clone()),
                        ..Link::default()
                    }));
                    link
                });
            let items: Vec<(String, Retained<MenuTarget>)> = shown
                .iter()
                .filter_map(|item| Some(((item.label)()?, item.sender.clone())))
                .collect();
            if let Some(link) = &link {
                entry.link = link.clone();
            }
            (items, link)
        });
        if items.is_empty() {
            return;
        }
        if let Some(link) = link {
            read_link(
                this,
                this.convertPoint_fromView(event.locationInWindow(), None),
                link,
            );
        }
        let mtm = MainThreadMarker::from(this);
        for (at, (label, sender)) in items.iter().enumerate() {
            // SAFETY: a new menu item with a title, an action the target implements and no key equivalent.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(label),
                    Some(sel!(pick:)),
                    &NSString::new(),
                )
            };
            unsafe { item.setTarget(Some(sender)) };
            menu.insertItem_atIndex(&item, at as isize);
        }
        menu.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), items.len() as isize);
    }

    /// The address of the link at a point of the page, through open shadow roots and frames of the same site.
    const LINK_AT: &str = r#"((x, y) => {
  const v = window.visualViewport;
  x += v ? v.offsetLeft : 0; y += v ? v.offsetTop : 0;
  let root = document;
  for (;;) {
    let el = root.elementFromPoint(x, y);
    while (el && el.shadowRoot) {
      const inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
    }
    if (!el) return '';
    if (el.localName === 'iframe' || el.localName === 'frame') {
      let inside = null;
      try { inside = el.contentDocument; } catch {}
      if (!inside) return '';
      const box = el.getBoundingClientRect();
      x -= box.left + el.clientLeft; y -= box.top + el.clientTop;
      root = inside;
      continue;
    }
    for (let at = el; at; at = at.parentElement || (at.getRootNode && at.getRootNode().host)) {
      if (at.localName !== 'a' && at.localName !== 'area') continue;
      const href = at.href && at.href.baseVal !== undefined ? at.href.baseVal : at.href;
      if (href) return new URL(href, at.baseURI).href;
    }
    return '';
  }
})"#;

    /// The selected text, in the page or in the field that has the focus (never a password).
    const SELECTED: &str = r#"(() => {
  const text = String(window.getSelection());
  const el = document.activeElement;
  if (text || !el || typeof el.selectionStart !== 'number' || el.type === 'password') return text;
  return el.value.slice(el.selectionStart, el.selectionEnd);
})()"#;

    fn read_link(webview: &WKWebView, point: NSPoint, link: Rc<RefCell<Link>>) {
        // SAFETY: plain getters of a live web view on the main thread.
        let scale = unsafe { webview.pageZoom() * webview.magnification() };
        let script = format!("{LINK_AT}({}, {})", point.x / scale, point.y / scale);
        evaluate(webview, &script, move |answer| {
            let address = (!answer.is_empty()).then_some(answer);
            let waiting = {
                let mut link = link.borrow_mut();
                link.read = Some(address.clone());
                link.waiting.take()
            };
            if let Some(on_pick) = waiting {
                follow(&link, address, &on_pick);
            }
        });
    }

    fn follow(link: &Rc<RefCell<Link>>, address: Option<String>, on_pick: &OnPick) {
        if let Some(link) = address {
            return on_pick(Picked {
                link,
                ..Picked::default()
            });
        }
        let Some(item) = link.borrow_mut().open.take() else {
            return;
        };
        on_pick(Picked::default());
        let (Some(action), mtm) = (item.action(), MainThreadMarker::from(&*item)) else {
            return;
        };
        // SAFETY: what picking the web view's own entry sends, to its own target.
        unsafe {
            NSApplication::sharedApplication(mtm).sendAction_to_from(
                action,
                item.target().as_deref(),
                Some(&item),
            );
        }
    }

    /// Runs a script over the page's document, in a world the page's own scripts do not reach, and hands over the string it
    /// answers (empty for anything else).
    fn evaluate(webview: &WKWebView, script: &str, then: impl Fn(String) + 'static) {
        let done = RcBlock::new(move |value: *mut AnyObject, _error: *mut NSError| {
            // SAFETY: the script answers a string (or nothing); anything else reads as empty.
            let answer = unsafe { value.as_ref() }
                .and_then(|value| value.downcast_ref::<NSString>())
                .map(|text| text.to_string())
                .unwrap_or_default();
            then(answer);
        });
        // SAFETY: evaluating a script in the page the menu was opened on; the block lives as long as the call needs.
        unsafe {
            let world = WKContentWorld::worldWithName(
                &NSString::from_str("tauri-kit-context-menu"),
                MainThreadMarker::from(webview),
            );
            webview.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(script),
                None,
                &world,
                Some(&done),
            )
        };
    }

    fn picked(key: usize, index: usize) {
        let found = ENTRIES.with(|entries| {
            let entries = entries.borrow();
            let entry = entries.get(&key)?;
            let item = entry.items.get(index)?;
            Some((
                entry.webview.load()?,
                item.target,
                item.on_pick.clone(),
                entry.link.clone(),
            ))
        });
        let Some((webview, target, on_pick, link)) = found else {
            return;
        };
        match target {
            Target::Page => on_pick(Picked::default()),
            Target::Selection => evaluate(&webview, SELECTED, move |selection| {
                if !selection.is_empty() {
                    on_pick(Picked {
                        selection,
                        ..Picked::default()
                    });
                }
            }),
            Target::Link => {
                let read = link.borrow().read.clone();
                match read {
                    Some(address) => follow(&link, address, &on_pick),
                    None => link.borrow_mut().waiting = Some(on_pick),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_menu_for, is_page_menu, Target};

    #[test]
    fn the_menu_for_the_page_itself_has_reload_and_nothing_for_a_selection_link_or_field() {
        assert!(is_page_menu([
            "WKMenuItemIdentifierGoBack",
            "WKMenuItemIdentifierReload"
        ]));
        assert!(!is_page_menu([
            "WKMenuItemIdentifierReload",
            "WKMenuItemIdentifierCopy"
        ]));
        assert!(!is_page_menu([
            "WKMenuItemIdentifierOpenLink",
            "WKMenuItemIdentifierReload"
        ]));
        assert!(!is_page_menu(["WKMenuItemIdentifierPaste"]));
        assert!(!is_page_menu([]));
    }

    #[test]
    fn the_menu_for_selected_text_is_the_one_with_a_copy_entry_that_can_be_picked() {
        let selected = [
            ("WKMenuItemIdentifierLookUp", true),
            ("WKMenuItemIdentifierCopy", true),
        ];
        assert!(is_menu_for(Target::Selection, &selected));
        let empty_field = [
            ("WKMenuItemIdentifierCopy", false),
            ("WKMenuItemIdentifierPaste", true),
        ];
        assert!(!is_menu_for(Target::Selection, &empty_field));
    }

    #[test]
    fn a_selected_link_is_both_a_link_and_a_selection() {
        let both = [
            ("WKMenuItemIdentifierOpenLink", true),
            ("WKMenuItemIdentifierOpenLinkInNewWindow", true),
            ("WKMenuItemIdentifierCopy", true),
        ];
        assert!(is_menu_for(Target::Link, &both));
        assert!(is_menu_for(Target::Selection, &both));
        assert!(!is_menu_for(Target::Page, &both));
        assert!(!is_menu_for(
            Target::Link,
            &[("WKMenuItemIdentifierReload", true)]
        ));
    }
}
