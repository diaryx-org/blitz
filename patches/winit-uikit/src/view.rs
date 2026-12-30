#![allow(clippy::unnecessary_cast)]
use std::cell::{Cell, RefCell};

use dpi::PhysicalPosition;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, Message, available, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect};
use objc2_foundation::{
    NSArray, NSComparisonResult, NSInteger, NSObject, NSRange, NSSet, NSString,
};
use objc2_ui_kit::{
    UIEvent, UIForceTouchCapability, UIGestureRecognizer, UIGestureRecognizerDelegate,
    UIGestureRecognizerState, UIKeyInput, UIPanGestureRecognizer, UIPinchGestureRecognizer,
    UIResponder, UIRotationGestureRecognizer, UITapGestureRecognizer, UITextInput,
    UITextInputStringTokenizer, UITextInputTraits, UITextPosition, UITextRange, UITouch,
    UITouchPhase, UITouchType, UITraitEnvironment, UIView,
};
use tracing::{debug, debug_span, trace_span};
use winit_core::event::{
    ButtonSource, ElementState, FingerId, Force, KeyEvent, PointerKind, PointerSource,
    TabletToolAngle, TabletToolButton, TabletToolData, TabletToolKind, TouchPhase, WindowEvent,
};
use winit_core::keyboard::{Key, KeyCode, KeyLocation, NamedKey, NativeKeyCode, PhysicalKey};

use super::app_state::{self, EventWrapper};
use super::frames::Frames;
use super::text_input::{self, Floating};
use super::window::WinitUIWindow;

pub struct WinitViewState {
    pinch_gesture_recognizer: RefCell<Option<Retained<UIPinchGestureRecognizer>>>,
    doubletap_gesture_recognizer: RefCell<Option<Retained<UITapGestureRecognizer>>>,
    rotation_gesture_recognizer: RefCell<Option<Retained<UIRotationGestureRecognizer>>>,
    pan_gesture_recognizer: RefCell<Option<Retained<UIPanGestureRecognizer>>>,

    // for iOS delta references the start of the Gesture
    rotation_last_delta: Cell<CGFloat>,
    pinch_last_delta: Cell<CGFloat>,
    pan_last_delta: Cell<CGPoint>,

    primary_finger: Cell<Option<FingerId>>,
    fingers: Cell<u8>,

    // leaf patch: when the view is drawn (`frames.rs`).
    frames: Frames,
}

define_class!(
    #[unsafe(super(UIView, UIResponder, NSObject))]
    #[name = "WinitUIView"]
    #[ivars = WinitViewState]
    pub(crate) struct WinitView;

    /// This documentation attribute makes rustfmt work for some reason?
    impl WinitView {
        // leaf patch: draws nothing, as the window is drawn on the display's ticks (`frames.rs`).
        // It is here because UIKit gives a view without one a content scale of 1, and with it the
        // screen's.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _rect: CGRect) {}

        #[unsafe(method(layoutSubviews))]
        fn layout_subviews(&self) {
            let _entered = debug_span!("layoutSubviews").entered();
            let mtm = MainThreadMarker::new().unwrap();
            let _: () = unsafe { msg_send![super(self), layoutSubviews] };

            let frame = self.frame();
            let scale_factor = self.contentScaleFactor() as f64;
            let size = dpi::LogicalSize {
                width: frame.size.width as f64,
                height: frame.size.height as f64,
            }
            .to_physical(scale_factor);

            let window = self.window().unwrap();
            app_state::handle_nonuser_event(mtm, EventWrapper::Window {
                window_id: window.id(),
                event: WindowEvent::SurfaceResized(size),
            });
        }

        #[unsafe(method(setContentScaleFactor:))]
        fn set_content_scale_factor(&self, untrusted_scale_factor: CGFloat) {
            let _entered = debug_span!("setContentScaleFactor:").entered();
            let mtm = MainThreadMarker::new().unwrap();
            let _: () =
                unsafe { msg_send![super(self), setContentScaleFactor: untrusted_scale_factor] };

            // `window` is null when `setContentScaleFactor` is invoked prior to `[UIWindow
            // makeKeyAndVisible]` at window creation time (either manually or internally by
            // UIKit when the `UIView` is first created), in which case we send no events here
            let window = match self.window() {
                Some(window) => window,
                None => return,
            };
            // `setContentScaleFactor` may be called with a value of 0, which means "reset the
            // content scale factor to a device-specific default value", so we can't use the
            // parameter here. We can query the actual factor using the getter
            let scale_factor = self.contentScaleFactor();
            assert!(
                !scale_factor.is_nan()
                    && scale_factor.is_finite()
                    && scale_factor.is_sign_positive()
                    && scale_factor > 0.0,
                "invalid scale_factor set on UIView",
            );
            let scale_factor = scale_factor as f64;
            let frame = self.frame();
            let size = dpi::LogicalSize {
                width: frame.size.width as f64,
                height: frame.size.height as f64,
            };
            let window_id = window.id();
            app_state::handle_nonuser_events(
                mtm,
                std::iter::once(EventWrapper::ScaleFactorChanged(app_state::ScaleFactorChanged {
                    window,
                    scale_factor,
                    suggested_size: size.to_physical(scale_factor),
                }))
                .chain(std::iter::once(EventWrapper::Window {
                    window_id,
                    event: WindowEvent::SurfaceResized(size.to_physical(scale_factor)),
                })),
            );
        }

        #[unsafe(method(safeAreaInsetsDidChange))]
        fn safe_area_changed(&self) {
            let _entered = debug_span!("safeAreaInsetsDidChange").entered();
            debug!("safeAreaInsetsDidChange was called, requesting redraw");
            // When the safe area changes we want to make sure to emit a redraw event
            self.ask_redraw();
        }

        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            let _entered = debug_span!("touchesBegan:withEvent:").entered();
            self.handle_touches(touches)
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            let _entered = debug_span!("touchesMoved:withEvent:").entered();
            self.handle_touches(touches)
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            let _entered = debug_span!("touchesEnded:withEvent:").entered();
            self.handle_touches(touches)
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            let _entered = debug_span!("touchesCancelled:withEvent:").entered();
            self.handle_touches(touches)
        }

        #[unsafe(method(pinchGesture:))]
        fn pinch_gesture(&self, recognizer: &UIPinchGestureRecognizer) {
            let _entered = debug_span!("pinchGesture:").entered();
            let window = self.window().unwrap();

            let (phase, delta) = match recognizer.state() {
                UIGestureRecognizerState::Began => {
                    self.ivars().pinch_last_delta.set(recognizer.scale());
                    (TouchPhase::Started, 0.0)
                },
                UIGestureRecognizerState::Changed => {
                    let last_scale: f64 = self.ivars().pinch_last_delta.replace(recognizer.scale());
                    (TouchPhase::Moved, recognizer.scale() - last_scale)
                },
                UIGestureRecognizerState::Ended => {
                    let last_scale: f64 = self.ivars().pinch_last_delta.replace(0.0);
                    (TouchPhase::Moved, recognizer.scale() - last_scale)
                },
                UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
                    self.ivars().rotation_last_delta.set(0.0);
                    // Pass -delta so that action is reversed
                    (TouchPhase::Cancelled, -recognizer.scale())
                },
                state => panic!("unexpected recognizer state: {state:?}"),
            };

            let gesture_event = EventWrapper::Window {
                window_id: window.id(),
                event: WindowEvent::PinchGesture { device_id: None, delta: delta as f64, phase },
            };

            let mtm = MainThreadMarker::new().unwrap();
            app_state::handle_nonuser_event(mtm, gesture_event);
        }

        #[unsafe(method(doubleTapGesture:))]
        fn double_tap_gesture(&self, recognizer: &UITapGestureRecognizer) {
            let _entered = debug_span!("doubleTapGesture:").entered();
            let window = self.window().unwrap();

            if recognizer.state() == UIGestureRecognizerState::Ended {
                let gesture_event = EventWrapper::Window {
                    window_id: window.id(),
                    event: WindowEvent::DoubleTapGesture { device_id: None },
                };

                let mtm = MainThreadMarker::new().unwrap();
                app_state::handle_nonuser_event(mtm, gesture_event);
            }
        }

        #[unsafe(method(rotationGesture:))]
        fn rotation_gesture(&self, recognizer: &UIRotationGestureRecognizer) {
            let _entered = debug_span!("rotationGesture:").entered();
            let window = self.window().unwrap();

            let (phase, delta) = match recognizer.state() {
                UIGestureRecognizerState::Began => {
                    self.ivars().rotation_last_delta.set(0.0);

                    (TouchPhase::Started, 0.0)
                },
                UIGestureRecognizerState::Changed => {
                    let last_rotation =
                        self.ivars().rotation_last_delta.replace(recognizer.rotation());

                    (TouchPhase::Moved, recognizer.rotation() - last_rotation)
                },
                UIGestureRecognizerState::Ended => {
                    let last_rotation = self.ivars().rotation_last_delta.replace(0.0);

                    (TouchPhase::Ended, recognizer.rotation() - last_rotation)
                },
                UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
                    self.ivars().rotation_last_delta.set(0.0);

                    // Pass -delta so that action is reversed
                    (TouchPhase::Cancelled, -recognizer.rotation())
                },
                state => panic!("unexpected recognizer state: {state:?}"),
            };

            // Make delta negative to match macos, convert to degrees
            let gesture_event = EventWrapper::Window {
                window_id: window.id(),
                event: WindowEvent::RotationGesture {
                    device_id: None,
                    delta: -delta.to_degrees() as _,
                    phase,
                },
            };

            let mtm = MainThreadMarker::new().unwrap();
            app_state::handle_nonuser_event(mtm, gesture_event);
        }

        #[unsafe(method(panGesture:))]
        fn pan_gesture(&self, recognizer: &UIPanGestureRecognizer) {
            let _entered = debug_span!("panGesture:").entered();
            let window = self.window().unwrap();

            let translation = recognizer.translationInView(Some(self));

            let (phase, dx, dy) = match recognizer.state() {
                UIGestureRecognizerState::Began => {
                    self.ivars().pan_last_delta.set(translation);

                    (TouchPhase::Started, 0.0, 0.0)
                },
                UIGestureRecognizerState::Changed => {
                    let last_pan: CGPoint = self.ivars().pan_last_delta.replace(translation);

                    let dx = translation.x - last_pan.x;
                    let dy = translation.y - last_pan.y;

                    (TouchPhase::Moved, dx, dy)
                },
                UIGestureRecognizerState::Ended => {
                    let last_pan: CGPoint =
                        self.ivars().pan_last_delta.replace(CGPoint { x: 0.0, y: 0.0 });

                    let dx = translation.x - last_pan.x;
                    let dy = translation.y - last_pan.y;

                    (TouchPhase::Ended, dx, dy)
                },
                UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
                    let last_pan: CGPoint =
                        self.ivars().pan_last_delta.replace(CGPoint { x: 0.0, y: 0.0 });

                    // Pass -delta so that action is reversed
                    (TouchPhase::Cancelled, -last_pan.x, -last_pan.y)
                },
                state => panic!("unexpected recognizer state: {state:?}"),
            };

            let gesture_event = EventWrapper::Window {
                window_id: window.id(),
                event: WindowEvent::PanGesture {
                    device_id: None,
                    delta: PhysicalPosition::new(dx as _, dy as _),
                    phase,
                },
            };

            let mtm = MainThreadMarker::new().unwrap();
            app_state::handle_nonuser_event(mtm, gesture_event);
        }

        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            let _entered = trace_span!("canBecomeFirstResponder").entered();
            true
        }
    }

    unsafe impl NSObjectProtocol for WinitView {}

    unsafe impl UIGestureRecognizerDelegate for WinitView {
        #[unsafe(method(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:))]
        fn should_recognize_simultaneously(
            &self,
            _gesture_recognizer: &UIGestureRecognizer,
            _other_gesture_recognizer: &UIGestureRecognizer,
        ) -> bool {
            let _entered = trace_span!(
                "gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:"
            )
            .entered();
            true
        }
    }

    // leaf patch: the keyboard's text traits, by what is being typed into
    // (`text_input.rs`).
    unsafe impl UITextInputTraits for WinitView {
        #[unsafe(method(keyboardType))]
        fn keyboard_type(&self) -> NSInteger {
            text_input::traits().0
        }

        #[unsafe(method(autocapitalizationType))]
        fn autocapitalization_type(&self) -> NSInteger {
            text_input::traits().1
        }

        #[unsafe(method(autocorrectionType))]
        fn autocorrection_type(&self) -> NSInteger {
            text_input::traits().2
        }

        #[unsafe(method(spellCheckingType))]
        fn spell_checking_type(&self) -> NSInteger {
            text_input::traits().3
        }

        #[unsafe(method(smartDashesType))]
        fn smart_dashes_type(&self) -> NSInteger {
            text_input::traits().4
        }

        #[unsafe(method(isSecureTextEntry))]
        fn is_secure_text_entry(&self) -> bool {
            text_input::traits().5
        }
    }

    // leaf patch: `insertText:` and `deleteBackward` edit the mirror when
    // the application gave one (`text_input.rs`), and are keys otherwise.
    unsafe impl UIKeyInput for WinitView {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            let _entered = debug_span!("hasText").entered();
            text_input::has_text()
        }

        #[unsafe(method(insertText:))]
        fn insert_text(&self, text: &NSString) {
            let _entered = debug_span!("insertText:").entered();
            text_input::insert_text(self, text)
        }

        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {
            let _entered = debug_span!("deleteBackward").entered();
            text_input::delete_backward(self)
        }
    }

    // leaf patch: `UITextInput`, over the application's mirror
    // (`text_input.rs`).
    unsafe impl UITextInput for WinitView {
        #[unsafe(method_id(textInRange:))]
        fn text_in_range(&self, range: &UITextRange) -> Option<Retained<NSString>> {
            text_input::text_in_range(range)
        }

        #[unsafe(method(replaceRange:withText:))]
        fn replace_range(&self, range: &UITextRange, text: &NSString) {
            let _entered = debug_span!("replaceRange:withText:").entered();
            text_input::replace_range(self, range, text)
        }

        #[unsafe(method_id(selectedTextRange))]
        fn selected_text_range(&self) -> Option<Retained<UITextRange>> {
            text_input::selected_text_range(MainThreadMarker::from(self))
        }

        #[unsafe(method(setSelectedTextRange:))]
        fn set_selected_text_range(&self, range: Option<&UITextRange>) {
            let _entered = debug_span!("setSelectedTextRange:").entered();
            text_input::set_selected_text_range(range)
        }

        #[unsafe(method_id(markedTextRange))]
        fn marked_text_range(&self) -> Option<Retained<UITextRange>> {
            text_input::marked_text_range(MainThreadMarker::from(self))
        }

        #[unsafe(method_id(markedTextStyle))]
        fn marked_text_style(&self) -> Option<Retained<AnyObject>> {
            None
        }

        #[unsafe(method(setMarkedTextStyle:))]
        fn set_marked_text_style(&self, _style: Option<&AnyObject>) {}

        #[unsafe(method(setMarkedText:selectedRange:))]
        fn set_marked_text(&self, text: Option<&NSString>, selected: NSRange) {
            let _entered = debug_span!("setMarkedText:selectedRange:").entered();
            text_input::set_marked_text(text, selected)
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            let _entered = debug_span!("unmarkText").entered();
            text_input::unmark_text()
        }

        #[unsafe(method_id(beginningOfDocument))]
        fn beginning_of_document(&self) -> Retained<UITextPosition> {
            text_input::beginning(MainThreadMarker::from(self))
        }

        #[unsafe(method_id(endOfDocument))]
        fn end_of_document(&self) -> Retained<UITextPosition> {
            text_input::end(MainThreadMarker::from(self))
        }

        #[unsafe(method_id(textRangeFromPosition:toPosition:))]
        fn text_range_from(
            &self,
            from: &UITextPosition,
            to: &UITextPosition,
        ) -> Option<Retained<UITextRange>> {
            text_input::range_between(MainThreadMarker::from(self), from, to)
        }

        #[unsafe(method_id(positionFromPosition:offset:))]
        fn position_from_offset(
            &self,
            from: &UITextPosition,
            offset: NSInteger,
        ) -> Option<Retained<UITextPosition>> {
            text_input::position_by(MainThreadMarker::from(self), from, offset)
        }

        #[unsafe(method_id(positionFromPosition:inDirection:offset:))]
        fn position_from_direction(
            &self,
            from: &UITextPosition,
            direction: NSInteger,
            offset: NSInteger,
        ) -> Option<Retained<UITextPosition>> {
            text_input::position_toward(MainThreadMarker::from(self), from, direction, offset)
        }

        #[unsafe(method(comparePosition:toPosition:))]
        fn compare_position(&self, a: &UITextPosition, b: &UITextPosition) -> NSComparisonResult {
            text_input::compare(a, b)
        }

        #[unsafe(method(offsetFromPosition:toPosition:))]
        fn offset_from(&self, from: &UITextPosition, to: &UITextPosition) -> NSInteger {
            text_input::offset_between(from, to)
        }

        #[unsafe(method_id(inputDelegate))]
        fn input_delegate(&self) -> Option<Retained<AnyObject>> {
            text_input::input_delegate()
        }

        #[unsafe(method(setInputDelegate:))]
        fn set_input_delegate(&self, delegate: Option<&AnyObject>) {
            text_input::set_input_delegate(delegate)
        }

        #[unsafe(method_id(tokenizer))]
        fn tokenizer(&self) -> Retained<UITextInputStringTokenizer> {
            text_input::tokenizer(self)
        }

        #[unsafe(method_id(positionWithinRange:farthestInDirection:))]
        fn position_within_range(
            &self,
            range: &UITextRange,
            direction: NSInteger,
        ) -> Option<Retained<UITextPosition>> {
            text_input::farthest(MainThreadMarker::from(self), range, direction)
        }

        #[unsafe(method_id(characterRangeByExtendingPosition:inDirection:))]
        fn character_range_extending(
            &self,
            from: &UITextPosition,
            direction: NSInteger,
        ) -> Option<Retained<UITextRange>> {
            text_input::extending(MainThreadMarker::from(self), from, direction)
        }

        #[unsafe(method(baseWritingDirectionForPosition:inDirection:))]
        fn base_writing_direction(&self, _at: &UITextPosition, _direction: NSInteger) -> NSInteger {
            // `NSWritingDirectionNatural`.
            -1
        }

        #[unsafe(method(setBaseWritingDirection:forRange:))]
        fn set_base_writing_direction(&self, _direction: NSInteger, _range: &UITextRange) {}

        #[unsafe(method(firstRectForRange:))]
        fn first_rect_for_range(&self, _range: &UITextRange) -> CGRect {
            text_input::first_rect()
        }

        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect_for_position(&self, _at: &UITextPosition) -> CGRect {
            text_input::caret_rect()
        }

        #[unsafe(method_id(selectionRectsForRange:))]
        fn selection_rects_for_range(&self, _range: &UITextRange) -> Retained<NSArray<AnyObject>> {
            text_input::selection_rects()
        }

        #[unsafe(method_id(closestPositionToPoint:))]
        fn closest_position_to_point(&self, _point: CGPoint) -> Retained<UITextPosition> {
            text_input::closest_position(MainThreadMarker::from(self))
        }

        #[unsafe(method_id(closestPositionToPoint:withinRange:))]
        fn closest_position_within(
            &self,
            _point: CGPoint,
            range: &UITextRange,
        ) -> Option<Retained<UITextPosition>> {
            text_input::closest_position_within(MainThreadMarker::from(self), range)
        }

        #[unsafe(method_id(characterRangeAtPoint:))]
        fn character_range_at_point(&self, _point: CGPoint) -> Retained<UITextRange> {
            text_input::character_range_at(MainThreadMarker::from(self))
        }

        #[unsafe(method_id(textInputView))]
        fn text_input_view(&self) -> Retained<UIView> {
            self.retain().into_super()
        }

        #[unsafe(method(beginFloatingCursorAtPoint:))]
        fn begin_floating_cursor(&self, point: CGPoint) {
            let _entered = debug_span!("beginFloatingCursorAtPoint:").entered();
            text_input::floating(Floating::Began(text_input::point(point)))
        }

        #[unsafe(method(updateFloatingCursorAtPoint:))]
        fn update_floating_cursor(&self, point: CGPoint) {
            text_input::floating(Floating::Moved(text_input::point(point)))
        }

        #[unsafe(method(endFloatingCursor))]
        fn end_floating_cursor(&self) {
            let _entered = debug_span!("endFloatingCursor").entered();
            text_input::floating(Floating::Ended)
        }
    }
);

impl WinitView {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        scale_factor: Option<f64>,
        frame: CGRect,
    ) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(WinitViewState {
            pinch_gesture_recognizer: RefCell::new(None),
            doubletap_gesture_recognizer: RefCell::new(None),
            rotation_gesture_recognizer: RefCell::new(None),
            pan_gesture_recognizer: RefCell::new(None),

            rotation_last_delta: Cell::new(0.0),
            pinch_last_delta: Cell::new(0.0),
            pan_last_delta: Cell::new(CGPoint { x: 0.0, y: 0.0 }),

            primary_finger: Cell::new(None),
            fingers: Cell::new(0),

            frames: Frames::default(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        this.setMultipleTouchEnabled(true);

        if let Some(scale_factor) = scale_factor {
            this.setContentScaleFactor(scale_factor as _);
        }

        // leaf patch: the view the keyboard edits through (`text_input.rs`).
        text_input::adopt(&this);

        this
    }

    /// leaf patch: have the view drawn on the display's next tick (`frames.rs`).
    pub(crate) fn ask_redraw(&self) {
        self.ivars().frames.ask(self);
    }

    /// leaf patch: when the view is drawn, for `frames.rs`.
    pub(crate) fn frames(&self) -> &Frames {
        &self.ivars().frames
    }

    /// leaf patch: the window, for `text_input.rs`.
    pub(crate) fn winit_window(&self) -> Option<Retained<WinitUIWindow>> {
        self.window()
    }

    fn window(&self) -> Option<Retained<WinitUIWindow>> {
        // `WinitView`s should always be installed in a `WinitUIWindow`
        (**self).window().map(|window| window.downcast().unwrap())
    }

    pub(crate) fn recognize_pinch_gesture(&self, should_recognize: bool) {
        let mtm = MainThreadMarker::from(self);
        if should_recognize {
            if self.ivars().pinch_gesture_recognizer.borrow().is_none() {
                let pinch = unsafe {
                    UIPinchGestureRecognizer::initWithTarget_action(
                        mtm.alloc(),
                        Some(self),
                        Some(sel!(pinchGesture:)),
                    )
                };
                pinch.setDelegate(Some(ProtocolObject::from_ref(self)));
                self.addGestureRecognizer(&pinch);
                self.ivars().pinch_gesture_recognizer.replace(Some(pinch));
            }
        } else if let Some(recognizer) = self.ivars().pinch_gesture_recognizer.take() {
            self.removeGestureRecognizer(&recognizer);
        }
    }

    pub(crate) fn recognize_pan_gesture(
        &self,
        should_recognize: bool,
        minimum_number_of_touches: u8,
        maximum_number_of_touches: u8,
    ) {
        let mtm = MainThreadMarker::from(self);
        if should_recognize {
            if self.ivars().pan_gesture_recognizer.borrow().is_none() {
                let pan = unsafe {
                    UIPanGestureRecognizer::initWithTarget_action(
                        mtm.alloc(),
                        Some(self),
                        Some(sel!(panGesture:)),
                    )
                };
                pan.setDelegate(Some(ProtocolObject::from_ref(self)));
                pan.setMinimumNumberOfTouches(minimum_number_of_touches as _);
                pan.setMaximumNumberOfTouches(maximum_number_of_touches as _);
                self.addGestureRecognizer(&pan);
                self.ivars().pan_gesture_recognizer.replace(Some(pan));
            }
        } else if let Some(recognizer) = self.ivars().pan_gesture_recognizer.take() {
            self.removeGestureRecognizer(&recognizer);
        }
    }

    pub(crate) fn recognize_doubletap_gesture(&self, should_recognize: bool) {
        let mtm = MainThreadMarker::from(self);
        if should_recognize {
            if self.ivars().doubletap_gesture_recognizer.borrow().is_none() {
                let tap = unsafe {
                    UITapGestureRecognizer::initWithTarget_action(
                        mtm.alloc(),
                        Some(self),
                        Some(sel!(doubleTapGesture:)),
                    )
                };
                tap.setDelegate(Some(ProtocolObject::from_ref(self)));
                tap.setNumberOfTapsRequired(2);
                tap.setNumberOfTouchesRequired(1);
                self.addGestureRecognizer(&tap);
                self.ivars().doubletap_gesture_recognizer.replace(Some(tap));
            }
        } else if let Some(recognizer) = self.ivars().doubletap_gesture_recognizer.take() {
            self.removeGestureRecognizer(&recognizer);
        }
    }

    pub(crate) fn recognize_rotation_gesture(&self, should_recognize: bool) {
        let mtm = MainThreadMarker::from(self);
        if should_recognize {
            if self.ivars().rotation_gesture_recognizer.borrow().is_none() {
                let rotation = unsafe {
                    UIRotationGestureRecognizer::initWithTarget_action(
                        mtm.alloc(),
                        Some(self),
                        Some(sel!(rotationGesture:)),
                    )
                };
                rotation.setDelegate(Some(ProtocolObject::from_ref(self)));
                self.addGestureRecognizer(&rotation);
                self.ivars().rotation_gesture_recognizer.replace(Some(rotation));
            }
        } else if let Some(recognizer) = self.ivars().rotation_gesture_recognizer.take() {
            self.removeGestureRecognizer(&recognizer);
        }
    }

    fn handle_touches(&self, touches: &NSSet<UITouch>) {
        let window = self.window().unwrap();
        let mut touch_events = Vec::new();
        for touch in touches {
            super::frames::touched(touch.timestamp());
            let logical_location = touch.locationInView(None);
            let touch_type = touch.r#type();
            let force = if available!(ios = 9.0, tvos = 9.0, visionos = 1.0) {
                let use_force = match touch_type {
                    UITouchType::Pencil => true,
                    _ => {
                        let trait_collection = self.traitCollection();
                        trait_collection.forceTouchCapability() == UIForceTouchCapability::Available
                    },
                };

                if use_force {
                    let force = touch.force();
                    let max_possible_force = touch.maximumPossibleForce();
                    Some(Force::Calibrated {
                        force: force as _,
                        max_possible_force: max_possible_force as _,
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let touch_id = Retained::as_ptr(&touch) as usize;
            let phase = touch.phase();
            let position = {
                let scale_factor = self.contentScaleFactor();
                PhysicalPosition::from_logical::<(f64, f64), f64>(
                    (logical_location.x as _, logical_location.y as _),
                    scale_factor as f64,
                )
            };
            let window_id = window.id();
            let finger_id = FingerId::from_raw(touch_id);

            let ivars = self.ivars();

            match phase {
                UITouchPhase::Began => {
                    let primary = if let UITouchType::Pencil = touch_type {
                        true
                    } else {
                        ivars.fingers.set(ivars.fingers.get() + 1);
                        // Keep the primary finger around until we clear all the fingers to
                        // recognize it when user briefly removes it.
                        match ivars.primary_finger.get() {
                            Some(primary_id) => primary_id == finger_id,
                            None => {
                                debug_assert_eq!(
                                    ivars.fingers.get(),
                                    1,
                                    "number of fingers were not counted correctly"
                                );
                                ivars.primary_finger.set(Some(finger_id));
                                true
                            },
                        }
                    };

                    touch_events.push(EventWrapper::Window {
                        window_id,
                        event: WindowEvent::PointerEntered {
                            device_id: None,
                            primary,
                            position,
                            kind: if let UITouchType::Pencil = touch_type {
                                PointerKind::TabletTool(TabletToolKind::Pencil)
                            } else {
                                PointerKind::Touch(finger_id)
                            },
                        },
                    });
                    touch_events.push(EventWrapper::Window {
                        window_id,
                        event: WindowEvent::PointerButton {
                            device_id: None,
                            primary,
                            state: ElementState::Pressed,
                            position,
                            button: if let UITouchType::Pencil = touch_type {
                                let tool_data = self.tablet_tool_data_for_pencil(&touch);
                                ButtonSource::TabletTool {
                                    kind: TabletToolKind::Pencil,
                                    button: TabletToolButton::Contact,
                                    data: tool_data,
                                }
                            } else {
                                ButtonSource::Touch { finger_id, force }
                            },
                            is_macos_activation_click: false,
                        },
                    });
                },
                UITouchPhase::Moved => {
                    let (primary, source) = if let UITouchType::Pencil = touch_type {
                        let tool_data = self.tablet_tool_data_for_pencil(&touch);
                        (true, PointerSource::TabletTool {
                            kind: TabletToolKind::Pencil,
                            data: tool_data,
                        })
                    } else {
                        (ivars.primary_finger.get().unwrap() == finger_id, PointerSource::Touch {
                            finger_id,
                            force,
                        })
                    };

                    touch_events.push(EventWrapper::Window {
                        window_id,
                        event: WindowEvent::PointerMoved {
                            device_id: None,
                            primary,
                            position,
                            source,
                        },
                    });
                },
                // 2 is UITouchPhase::Stationary and is not expected here
                UITouchPhase::Ended | UITouchPhase::Cancelled => {
                    let primary = if let UITouchType::Pencil = touch_type {
                        true
                    } else {
                        ivars.fingers.set(ivars.fingers.get() - 1);
                        let primary = ivars.primary_finger.get().unwrap() == finger_id;
                        if ivars.fingers.get() == 0 {
                            ivars.primary_finger.set(None);
                        }
                        primary
                    };

                    if let UITouchPhase::Ended = phase {
                        touch_events.push(EventWrapper::Window {
                            window_id,
                            event: WindowEvent::PointerButton {
                                device_id: None,
                                primary,
                                state: ElementState::Released,
                                position,
                                button: if let UITouchType::Pencil = touch_type {
                                    let tool_data = self.tablet_tool_data_for_pencil(&touch);
                                    ButtonSource::TabletTool {
                                        kind: TabletToolKind::Pencil,
                                        button: TabletToolButton::Contact,
                                        data: tool_data,
                                    }
                                } else {
                                    ButtonSource::Touch { finger_id, force }
                                },
                                is_macos_activation_click: false,
                            },
                        });
                    }

                    touch_events.push(EventWrapper::Window {
                        window_id,
                        event: WindowEvent::PointerLeft {
                            device_id: None,
                            primary,
                            position: Some(position),
                            kind: if let UITouchType::Pencil = touch_type {
                                PointerKind::TabletTool(TabletToolKind::Pencil)
                            } else {
                                PointerKind::Touch(finger_id)
                            },
                        },
                    });
                },
                _ => panic!("unexpected touch phase: {phase:?}"),
            }
        }
        let mtm = MainThreadMarker::new().unwrap();
        app_state::handle_nonuser_events(mtm, touch_events);
    }

    fn tablet_tool_data_for_pencil(&self, touch: &UITouch) -> TabletToolData {
        let force = if available!(ios = 9.0, tvos = 9.0, visionos = 1.0) {
            let force_val = touch.force();
            let max_force = touch.maximumPossibleForce();
            Some(Force::Calibrated { force: force_val as _, max_possible_force: max_force as _ })
        } else {
            None
        };

        let angle = if available!(ios = 9.1, tvos = 9.0, visionos = 1.0) {
            let altitude = touch.altitudeAngle();
            let azimuth = touch.azimuthAngleInView(Some(self));
            Some(TabletToolAngle { altitude: altitude as _, azimuth: azimuth as _ })
        } else {
            None
        };

        TabletToolData {
            force,
            tangential_force: None, // iOS doesn't provide barrel pressure
            twist: None,            // iOS doesn't provide rotation/twist
            tilt: None,             // Will be calculated from angle if needed
            angle,
        }
    }

    pub(crate) fn handle_insert_text(&self, text: &NSString) {
        let window = self.window().unwrap();
        let window_id = window.id();
        let mtm = MainThreadMarker::new().unwrap();
        // send individual events for each character
        app_state::handle_nonuser_events(
            mtm,
            text.to_string().chars().flat_map(|c| {
                let text = smol_str::SmolStr::from_iter([c]);
                // Emit both press and release events
                [ElementState::Pressed, ElementState::Released].map(|state| EventWrapper::Window {
                    window_id,
                    event: WindowEvent::KeyboardInput {
                        device_id: None,
                        event: KeyEvent {
                            text: if state == ElementState::Pressed {
                                Some(text.clone())
                            } else {
                                None
                            },
                            state,
                            location: KeyLocation::Standard,
                            repeat: false,
                            logical_key: Key::Character(text.clone()),
                            physical_key: PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                            text_with_all_modifiers: if state == ElementState::Pressed {
                                Some(text.clone())
                            } else {
                                None
                            },
                            key_without_modifiers: Key::Character(text.clone()),
                        },
                        is_synthetic: false,
                    },
                })
            }),
        );
    }

    pub(crate) fn handle_delete_backward(&self) {
        let window = self.window().unwrap();
        let window_id = window.id();
        let mtm = MainThreadMarker::new().unwrap();
        app_state::handle_nonuser_events(
            mtm,
            [ElementState::Pressed, ElementState::Released].map(|state| EventWrapper::Window {
                window_id,
                event: WindowEvent::KeyboardInput {
                    device_id: None,
                    event: KeyEvent {
                        state,
                        logical_key: Key::Named(NamedKey::Backspace),
                        physical_key: PhysicalKey::Code(KeyCode::Backspace),
                        repeat: false,
                        location: KeyLocation::Standard,
                        text: None,
                        text_with_all_modifiers: None,
                        key_without_modifiers: Key::Named(NamedKey::Backspace),
                    },
                    is_synthetic: false,
                },
            }),
        );
    }
}
