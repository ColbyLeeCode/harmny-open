//! Global input listener for push-to-talk when the window is unfocused.
//!
//! Uses `rdev` to listen for keyboard and mouse events at the OS level,
//! allowing PTT to work even when a game or other application has focus —
//! just like Discord.

use crate::settings::{SerKey, SerMouseButton};

// ─── Event type ──────────────────────────────────────────────────────────────

/// A global key or mouse press/release event, already converted to our
/// serializable types so the main handler can match against `PttBinding`.
#[derive(Debug, Clone)]
pub enum GlobalInputEvent {
    KeyPressed(SerKey),
    KeyReleased(SerKey),
    MousePressed(SerMouseButton),
    MouseReleased(SerMouseButton),
}

// ─── Subscription ────────────────────────────────────────────────────────────

/// Create an iced Subscription that listens for global keyboard/mouse events.
///
/// The listener runs in a dedicated OS thread for the lifetime of the
/// application.  Events are bridged to the iced async runtime through a
/// channel.  Only keyboard press/release and mouse button press/release events
/// are forwarded; mouse-move and scroll events are silently dropped.
pub fn subscription() -> iced::Subscription<GlobalInputEvent> {
    iced::Subscription::run(global_input_stream)
}

fn global_input_stream() -> impl futures::Stream<Item = GlobalInputEvent> {
    iced::stream::channel(
        64,
        |mut output: futures::channel::mpsc::Sender<GlobalInputEvent>| async move {
            #[cfg(target_os = "macos")]
            {
                use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
                use core_graphics::event::{
                    CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
                    CGEventTapProxy, CGEventType,
                };
                use futures::SinkExt;
                use std::sync::{Arc, Mutex};

                let runloop_mutex = Arc::new(Mutex::new(None));
                let runloop_clone = runloop_mutex.clone();

                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<GlobalInputEvent>();

                std::thread::Builder::new()
                    .name("global-input-hook-mac".into())
                    .spawn(move || {
                        let tap = match CGEventTap::new(
                            CGEventTapLocation::HID,
                            CGEventTapPlacement::HeadInsertEventTap,
                            CGEventTapOptions::ListenOnly,
                            vec![
                                CGEventType::KeyDown,
                                CGEventType::KeyUp,
                                CGEventType::LeftMouseDown,
                                CGEventType::LeftMouseUp,
                                CGEventType::RightMouseDown,
                                CGEventType::RightMouseUp,
                                CGEventType::OtherMouseDown,
                                CGEventType::OtherMouseUp,
                            ],
                            move |_proxy, cg_event_type, cg_event| {
                                let event = match cg_event_type {
                                    CGEventType::KeyDown => {
                                        let code = cg_event.get_integer_value_field(core_graphics::event::EventField::KEYBOARD_EVENT_KEYCODE);
                                        macos_keycode_to_ser(code as u16).map(GlobalInputEvent::KeyPressed)
                                    }
                                    CGEventType::KeyUp => {
                                        let code = cg_event.get_integer_value_field(core_graphics::event::EventField::KEYBOARD_EVENT_KEYCODE);
                                        macos_keycode_to_ser(code as u16).map(GlobalInputEvent::KeyReleased)
                                    }
                                    CGEventType::LeftMouseDown => Some(GlobalInputEvent::MousePressed(SerMouseButton::Left)),
                                    CGEventType::LeftMouseUp => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Left)),
                                    CGEventType::RightMouseDown => Some(GlobalInputEvent::MousePressed(SerMouseButton::Right)),
                                    CGEventType::RightMouseUp => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Right)),
                                    CGEventType::OtherMouseDown => {
                                        let btn = cg_event.get_integer_value_field(core_graphics::event::EventField::MOUSE_EVENT_BUTTON_NUMBER);
                                        match btn {
                                            2 => Some(GlobalInputEvent::MousePressed(SerMouseButton::Middle)),
                                            3 => Some(GlobalInputEvent::MousePressed(SerMouseButton::Back)),
                                            4 => Some(GlobalInputEvent::MousePressed(SerMouseButton::Forward)),
                                            n => Some(GlobalInputEvent::MousePressed(SerMouseButton::Other(n as u16))),
                                        }
                                    }
                                    CGEventType::OtherMouseUp => {
                                        let btn = cg_event.get_integer_value_field(core_graphics::event::EventField::MOUSE_EVENT_BUTTON_NUMBER);
                                        match btn {
                                            2 => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Middle)),
                                            3 => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Back)),
                                            4 => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Forward)),
                                            n => Some(GlobalInputEvent::MouseReleased(SerMouseButton::Other(n as u16))),
                                        }
                                    }
                                    _ => None,
                                };

                                if let Some(ev) = event {
                                    let _ = tx.send(ev);
                                }
                                None // Return None for ListenOnly taps
                            },
                        ) {
                            Ok(t) => t,
                            Err(_) => {
                                tracing::error!("Failed to create CGEventTap. Ensure Accessibility permissions are granted in System Settings.");
                                return;
                            }
                        };

                        let rl = CFRunLoop::get_current();
                        *runloop_clone.lock().unwrap() = Some(rl.clone());

                        unsafe {
                            let loop_source = tap.mach_port.create_runloop_source(0).unwrap();
                            rl.add_source(&loop_source, kCFRunLoopCommonModes);
                            tap.enable();
                            CFRunLoop::run_current();
                        }
                    })
                    .expect("failed to spawn global-input-hook-mac thread");

                while let Some(ev) = rx.recv().await {
                    let _ = output.send(ev).await;
                }

                if let Some(rl) = {
                    let mut guard = runloop_mutex.lock().unwrap();
                    guard.take()
                } {
                    rl.stop();
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                use futures::SinkExt;

                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<GlobalInputEvent>();

                // Spawn the rdev low-level hook in a dedicated OS thread.
                // On Windows this installs WH_KEYBOARD_LL / WH_MOUSE_LL hooks
                // which fire regardless of which window has focus.
                std::thread::Builder::new()
                    .name("global-input-hook".into())
                    .spawn(move || {
                        if let Err(e) = rdev::listen(move |event| {
                            if let Some(ev) = convert_event(&event) {
                                let _ = tx.send(ev);
                            }
                        }) {
                            tracing::error!("Global input listener failed: {e:?}");
                        }
                    })
                    .expect("failed to spawn global-input-hook thread");

                // Bridge events from the OS thread to the iced stream.
                while let Some(ev) = rx.recv().await {
                    let _ = output.send(ev).await;
                }

                // Keep the subscription alive if the listener thread exits unexpectedly.
                tracing::warn!("global input channel closed — PTT will only work while focused");
                futures::future::pending::<()>().await;
            }
        },
    )
}

// ─── Event conversion ────────────────────────────────────────────────────────

/// Convert an rdev event to our `GlobalInputEvent`, returning `None` for
/// event types we don't care about (mouse move, scroll, etc.).
fn convert_event(event: &rdev::Event) -> Option<GlobalInputEvent> {
    match event.event_type {
        rdev::EventType::KeyPress(key) => rdev_key_to_ser(&key).map(GlobalInputEvent::KeyPressed),
        rdev::EventType::KeyRelease(key) => {
            rdev_key_to_ser(&key).map(GlobalInputEvent::KeyReleased)
        }
        rdev::EventType::ButtonPress(btn) => {
            rdev_button_to_ser(&btn).map(GlobalInputEvent::MousePressed)
        }
        rdev::EventType::ButtonRelease(btn) => {
            rdev_button_to_ser(&btn).map(GlobalInputEvent::MouseReleased)
        }
        // Ignore mouse move, wheel, and other events.
        _ => None,
    }
}

// ─── rdev → SerKey mapping ───────────────────────────────────────────────────

/// Map an `rdev::Key` to our `SerKey` type.
///
/// Named keys use the same debug-format strings that iced's
/// `keyboard::key::Named` produces (e.g. `"Space"`, `"Enter"`), so they
/// match bindings captured through the in-app UI.
fn rdev_key_to_ser(key: &rdev::Key) -> Option<SerKey> {
    let named = |s: &str| Some(SerKey::Named(s.into()));
    let ch = |s: &str| Some(SerKey::Character(s.into()));

    match key {
        // ── Named keys ────────────────────────────────────────────
        rdev::Key::Space => named("Space"),
        rdev::Key::Return => named("Enter"),
        rdev::Key::Tab => named("Tab"),
        rdev::Key::Backspace => named("Backspace"),
        rdev::Key::Delete => named("Delete"),
        rdev::Key::Escape => named("Escape"),
        rdev::Key::Home => named("Home"),
        rdev::Key::End => named("End"),
        rdev::Key::PageUp => named("PageUp"),
        rdev::Key::PageDown => named("PageDown"),
        rdev::Key::UpArrow => named("ArrowUp"),
        rdev::Key::DownArrow => named("ArrowDown"),
        rdev::Key::LeftArrow => named("ArrowLeft"),
        rdev::Key::RightArrow => named("ArrowRight"),
        rdev::Key::CapsLock => named("CapsLock"),
        rdev::Key::ScrollLock => named("ScrollLock"),
        rdev::Key::NumLock => named("NumLock"),
        rdev::Key::PrintScreen => named("PrintScreen"),
        rdev::Key::Pause => named("Pause"),
        rdev::Key::Insert => named("Insert"),

        // ── Function keys ─────────────────────────────────────────
        rdev::Key::F1 => named("F1"),
        rdev::Key::F2 => named("F2"),
        rdev::Key::F3 => named("F3"),
        rdev::Key::F4 => named("F4"),
        rdev::Key::F5 => named("F5"),
        rdev::Key::F6 => named("F6"),
        rdev::Key::F7 => named("F7"),
        rdev::Key::F8 => named("F8"),
        rdev::Key::F9 => named("F9"),
        rdev::Key::F10 => named("F10"),
        rdev::Key::F11 => named("F11"),
        rdev::Key::F12 => named("F12"),

        // ── Modifier keys ─────────────────────────────────────────
        rdev::Key::ShiftLeft | rdev::Key::ShiftRight => named("Shift"),
        rdev::Key::ControlLeft | rdev::Key::ControlRight => named("Control"),
        rdev::Key::Alt | rdev::Key::AltGr => named("Alt"),
        rdev::Key::MetaLeft | rdev::Key::MetaRight => named("Super"),

        // ── Letter keys ───────────────────────────────────────────
        rdev::Key::KeyA => ch("a"),
        rdev::Key::KeyB => ch("b"),
        rdev::Key::KeyC => ch("c"),
        rdev::Key::KeyD => ch("d"),
        rdev::Key::KeyE => ch("e"),
        rdev::Key::KeyF => ch("f"),
        rdev::Key::KeyG => ch("g"),
        rdev::Key::KeyH => ch("h"),
        rdev::Key::KeyI => ch("i"),
        rdev::Key::KeyJ => ch("j"),
        rdev::Key::KeyK => ch("k"),
        rdev::Key::KeyL => ch("l"),
        rdev::Key::KeyM => ch("m"),
        rdev::Key::KeyN => ch("n"),
        rdev::Key::KeyO => ch("o"),
        rdev::Key::KeyP => ch("p"),
        rdev::Key::KeyQ => ch("q"),
        rdev::Key::KeyR => ch("r"),
        rdev::Key::KeyS => ch("s"),
        rdev::Key::KeyT => ch("t"),
        rdev::Key::KeyU => ch("u"),
        rdev::Key::KeyV => ch("v"),
        rdev::Key::KeyW => ch("w"),
        rdev::Key::KeyX => ch("x"),
        rdev::Key::KeyY => ch("y"),
        rdev::Key::KeyZ => ch("z"),

        // ── Number row ────────────────────────────────────────────
        rdev::Key::Num0 => ch("0"),
        rdev::Key::Num1 => ch("1"),
        rdev::Key::Num2 => ch("2"),
        rdev::Key::Num3 => ch("3"),
        rdev::Key::Num4 => ch("4"),
        rdev::Key::Num5 => ch("5"),
        rdev::Key::Num6 => ch("6"),
        rdev::Key::Num7 => ch("7"),
        rdev::Key::Num8 => ch("8"),
        rdev::Key::Num9 => ch("9"),

        // ── Punctuation / symbols ─────────────────────────────────
        rdev::Key::BackQuote => ch("`"),
        rdev::Key::Minus => ch("-"),
        rdev::Key::Equal => ch("="),
        rdev::Key::LeftBracket => ch("["),
        rdev::Key::RightBracket => ch("]"),
        rdev::Key::BackSlash => ch("\\"),
        rdev::Key::SemiColon => ch(";"),
        rdev::Key::Quote => ch("'"),
        rdev::Key::Comma => ch(","),
        rdev::Key::Dot => ch("."),
        rdev::Key::Slash => ch("/"),

        // ── Numpad ────────────────────────────────────────────────
        rdev::Key::Kp0 => ch("0"),
        rdev::Key::Kp1 => ch("1"),
        rdev::Key::Kp2 => ch("2"),
        rdev::Key::Kp3 => ch("3"),
        rdev::Key::Kp4 => ch("4"),
        rdev::Key::Kp5 => ch("5"),
        rdev::Key::Kp6 => ch("6"),
        rdev::Key::Kp7 => ch("7"),
        rdev::Key::Kp8 => ch("8"),
        rdev::Key::Kp9 => ch("9"),
        rdev::Key::KpMinus => ch("-"),
        rdev::Key::KpPlus => ch("+"),
        rdev::Key::KpMultiply => ch("*"),
        rdev::Key::KpDivide => ch("/"),
        rdev::Key::KpReturn => named("Enter"),
        rdev::Key::KpDelete => named("Delete"),

        _ => None,
    }
}

// ─── rdev → SerMouseButton mapping ───────────────────────────────────────────

/// Map an `rdev::Button` to our `SerMouseButton` type.
fn rdev_button_to_ser(button: &rdev::Button) -> Option<SerMouseButton> {
    match button {
        rdev::Button::Left => Some(SerMouseButton::Left),
        rdev::Button::Right => Some(SerMouseButton::Right),
        rdev::Button::Middle => Some(SerMouseButton::Middle),
        // On Windows, XBUTTON1 (Back) = 1, XBUTTON2 (Forward) = 2.
        rdev::Button::Unknown(1) => Some(SerMouseButton::Back),
        rdev::Button::Unknown(2) => Some(SerMouseButton::Forward),
        rdev::Button::Unknown(n) => Some(SerMouseButton::Other(*n as u16)),
    }
}

// ─── macOS Keycode → SerKey mapping ──────────────────────────────────────────

#[cfg(target_os = "macos")]
fn macos_keycode_to_ser(code: u16) -> Option<SerKey> {
    let named = |s: &str| Some(SerKey::Named(s.into()));
    let ch = |s: &str| Some(SerKey::Character(s.into()));

    match code {
        0x00 => ch("a"),
        0x01 => ch("s"),
        0x02 => ch("d"),
        0x03 => ch("f"),
        0x04 => ch("h"),
        0x05 => ch("g"),
        0x06 => ch("z"),
        0x07 => ch("x"),
        0x08 => ch("c"),
        0x09 => ch("v"),
        0x0B => ch("b"),
        0x0C => ch("q"),
        0x0D => ch("w"),
        0x0E => ch("e"),
        0x0F => ch("r"),
        0x10 => ch("y"),
        0x11 => ch("t"),
        0x12 => ch("1"),
        0x13 => ch("2"),
        0x14 => ch("3"),
        0x15 => ch("4"),
        0x16 => ch("6"),
        0x17 => ch("5"),
        0x18 => ch("="),
        0x19 => ch("9"),
        0x1A => ch("7"),
        0x1B => ch("-"),
        0x1C => ch("8"),
        0x1D => ch("0"),
        0x1E => ch("]"),
        0x1F => ch("o"),
        0x20 => ch("u"),
        0x21 => ch("["),
        0x22 => ch("i"),
        0x23 => ch("p"),
        0x25 => ch("l"),
        0x26 => ch("j"),
        0x27 => ch("'"),
        0x28 => ch("k"),
        0x29 => ch(";"),
        0x2A => ch("\\"),
        0x2B => ch(","),
        0x2C => ch("/"),
        0x2D => ch("n"),
        0x2E => ch("m"),
        0x2F => ch("."),
        0x32 => ch("`"),
        0x41 => ch("."),        // KeypadDecimal
        0x43 => ch("*"),        // KeypadMultiply
        0x45 => ch("+"),        // KeypadPlus
        0x4B => ch("/"),        // KeypadDivide
        0x4C => named("Enter"), // KeypadEnter
        0x4E => ch("-"),        // KeypadMinus
        0x51 => ch("="),        // KeypadEquals
        0x52 => ch("0"),        // Keypad0
        0x53 => ch("1"),        // Keypad1
        0x54 => ch("2"),        // Keypad2
        0x55 => ch("3"),        // Keypad3
        0x56 => ch("4"),        // Keypad4
        0x57 => ch("5"),        // Keypad5
        0x58 => ch("6"),        // Keypad6
        0x59 => ch("7"),        // Keypad7
        0x5B => ch("8"),        // Keypad8
        0x5C => ch("9"),        // Keypad9
        0x24 => named("Enter"),
        0x30 => named("Tab"),
        0x31 => named("Space"),
        0x33 => named("Backspace"), // Check that iced matches
        0x35 => named("Escape"),
        0x37 => named("Super"), // Command
        0x38 => named("Shift"),
        0x39 => named("CapsLock"),
        0x3A => named("Alt"), // Option
        0x3B => named("Control"),
        0x3C => named("Shift"),   // RightShift
        0x3D => named("Alt"),     // RightOption
        0x3E => named("Control"), // RightControl
        0x40 => named("F17"),
        0x47 => named("NumLock"), // Clear
        0x48 => named("AudioVolumeUp"),
        0x49 => named("AudioVolumeDown"),
        0x4A => named("AudioVolumeMute"),
        0x60 => named("F5"),
        0x61 => named("F6"),
        0x62 => named("F7"),
        0x63 => named("F3"),
        0x64 => named("F8"),
        0x65 => named("F9"),
        0x67 => named("F11"),
        0x69 => named("F13"),
        0x6A => named("F16"),
        0x6B => named("F14"),
        0x6D => named("F10"),
        0x6F => named("F12"),
        0x71 => named("F15"),
        0x72 => named("Insert"), // Help
        0x73 => named("Home"),
        0x74 => named("PageUp"),
        0x75 => named("Delete"), // ForwardDelete
        0x76 => named("F4"),
        0x77 => named("End"),
        0x78 => named("F2"),
        0x79 => named("PageDown"),
        0x7A => named("F1"),
        0x7B => named("ArrowLeft"),
        0x7C => named("ArrowRight"),
        0x7D => named("ArrowDown"),
        0x7E => named("ArrowUp"),
        _ => None,
    }
}
