//! 点滅中の入力カーソル。本文とは別の小さなレイヤーに載せ、点滅では表示の有無だけを
//! 切り替える。本文を描き直さず、出力の更新範囲と間引きの記録にも触れない。
//!
//! 明示的なトランザクションは使わない。`drawRect:` の途中で変更を確定させず、本文と同じ
//! 回の画面更新に任せる。
use super::{AppKitSurface, FontSet, VIEW, View, rect, rgb};
use crate::{
    app::{App, Caret},
    paint::Cursor,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    ClassType, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool},
};
use objc2_app_kit::NSGraphicsContext;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
};
use objc2_foundation::NSString;
use objc2_quartz_core::CALayer;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

define_class!(
    // 自分で加えたレイヤーは、属性を変えるだけで既定のアニメーションが付く。
    #[unsafe(super(CALayer))]
    struct StillLayer;

    impl StillLayer {
        #[unsafe(method_id(actionForKey:))]
        fn action(&self, _key: &NSString) -> Option<Retained<AnyObject>> {
            None
        }
    }
);

thread_local! {
    static CURSOR: RefCell<CursorLayer> = RefCell::default();
}

#[derive(Default)]
struct CursorLayer {
    layer: Option<Retained<CALayer>>,
    look: Option<(Cursor, f64)>,
    /// 直前の本文がカーソルを省いて描かれ、代わりにこのレイヤーで出している。
    used: bool,
    lit: bool,
}

impl CursorLayer {
    fn attach(&mut self, host: &CALayer) -> Retained<CALayer> {
        let layer = self.layer.get_or_insert_with(|| {
            // SAFETY: 引数のない初期化で、CALayer の派生クラスの新しいオブジェクトを返す。
            let layer: Retained<StillLayer> = unsafe { msg_send![StillLayer::class(), new] };
            let layer = layer.into_super();
            layer.setZPosition(1.);
            layer.setHidden(true);
            layer
        });
        // AppKit がビューのレイヤーを作り直しても、次の描画で付け直す。
        if !layer
            .superlayer()
            .is_some_and(|parent| std::ptr::eq(&*parent, host))
        {
            host.addSublayer(layer);
        }
        layer.clone()
    }

    /// 本文と一緒に描く場合と同じ画素を載せる。用意できなければ false。
    fn dress(&mut self, layer: &CALayer, view: &View, app: &App, fresh: bool) -> bool {
        let Some(cursor) = Cursor::new(app) else {
            return false;
        };
        let window = view.window();
        let scale = window.as_ref().map_or(1., |w| w.backingScaleFactor());
        if !fresh
            && self
                .look
                .as_ref()
                .is_some_and(|(old, at)| *old == cursor && *at == scale)
        {
            return true;
        }
        self.look = None;
        let image = if cursor.glyph.is_some() {
            let space = window
                .and_then(|w| w.colorSpace())
                .and_then(|space| space.CGColorSpace());
            let fonts = FontSet::current(&app.font);
            let picture = picture(app, &cursor, scale, space.as_deref(), fonts);
            let Some(image) = picture.and_then(|cg| CGBitmapContextCreateImage(Some(&cg))) else {
                return false;
            };
            Some(image)
        } else {
            None
        };
        let [x, y, w, h] = cursor.area;
        layer.setFrame(view.convertRectToLayer(rect(x, y, w, h)));
        layer.setContentsScale(scale);
        layer.setBackgroundColor(Some(&rgb(cursor.color).CGColor()));
        // SAFETY: contents には CGImage か nil を渡し、レイヤー側が保持する。
        unsafe { layer.setContents(image.as_deref().map(AsRef::as_ref)) };
        self.look = Some((cursor, scale));
        true
    }

    fn show(&mut self, lit: bool) -> bool {
        if self.lit != lit
            && let Some(layer) = &self.layer
        {
            self.lit = lit;
            layer.setHidden(!lit);
            return true;
        }
        false
    }
}

/// ブロックと、その中で反転した文字。本文と同じ描画処理を使う。
pub(super) fn picture(
    app: &App,
    cursor: &Cursor,
    scale: f64,
    space: Option<&CGColorSpace>,
    fonts: Rc<FontSet>,
) -> Option<CFRetained<CGContext>> {
    let [x, y, w, h] = cursor.area;
    let px = |n: i32| (f64::from(n) * scale).round() as usize;
    let device;
    let space = match space {
        Some(space) => space,
        None => {
            device = CGColorSpace::new_device_rgb()?;
            &device
        }
    };
    // SAFETY: Core Graphics が領域を確保する。1 画素 4 バイトで、最後の 1 バイトは使わない。
    let cg = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            px(w),
            px(h),
            8,
            px(w) * 4,
            Some(space),
            5,
        )
    }?;
    CGContext::translate_ctm(Some(&cg), 0., px(h) as f64);
    CGContext::scale_ctm(Some(&cg), scale, -scale);
    CGContext::translate_ctm(Some(&cg), -f64::from(x), -f64::from(y));
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    cursor.draw(
        app,
        &mut AppKitSurface::with_fonts(&app.font, fonts, scale as f32),
    );
    NSGraphicsContext::restoreGraphicsState_class();
    Some(cg)
}

/// `drawRect:` で本文を描く前に呼ぶ。本文からカーソルを省くなら true。
pub(super) fn prepare(view: &View, app: &mut App, now: Instant, full: bool) -> bool {
    CURSOR.with_borrow_mut(|cursor| {
        let lit = view.layer().and_then(|host| {
            let layer = cursor.attach(&host);
            let lit = app.blink(now, false, schedule)?;
            // 書体の変更は必ず全面の描画を伴うので、そのときは絵を作り直す。
            cursor.dress(&layer, view, app, full).then_some(lit)
        });
        cursor.used = lit.is_some();
        cursor.show(lit.unwrap_or(false));
        cursor.used
    })
}

/// 予約した起床が届いたときと、本文を描き直さない入力の後に呼ぶ。
pub(super) fn refresh(view: &View, timer: bool) {
    let Ok(mut app) = view.ivars().try_borrow_mut() else {
        // 確認画面などの内側のループから呼ばれた。予約は一つのまま、少し待って確かめる。
        if timer {
            schedule(Duration::from_millis(100));
        }
        return;
    };
    CURSOR.with_borrow_mut(|cursor| {
        let used = cursor.used;
        let lit = app.blink(Instant::now(), timer, |delay| used && schedule(delay));
        // 点滅をやめる場面では、本文がカーソルを描き直すまで点灯させておく。
        if used && cursor.show(lit.unwrap_or(true)) {
            #[cfg(feature = "measure-ui")]
            crate::measure::blinked();
        }
    });
}

// 一度きりの予約。OS は待ち時間に応じた幅で、ほかの起床とまとめる。
fn schedule(delay: Duration) -> bool {
    DispatchTime::try_from(delay).is_ok_and(|when| {
        DispatchQueue::main()
            .after(when, || {
                VIEW.with_borrow(|slot| {
                    if let Some(view) = slot {
                        refresh(view, true);
                    }
                });
            })
            .is_ok()
    })
}

/// 「点滅しないカーソルを優先」を選んでいれば点滅させない。
/// macOS 15 で加わった関数なので、実行中の OS にあるかを調べてから呼ぶ。
pub(super) fn system_caret() -> Caret {
    type Preference = unsafe extern "C" fn() -> Bool;
    static PREFERENCE: OnceLock<Option<Preference>> = OnceLock::new();
    let preference = PREFERENCE.get_or_init(|| {
        let name = c"AXPrefersNonBlinkingTextInsertionIndicator";
        // SAFETY: 名前は NUL で終わる。見つかれば、引数なしで BOOL を返す公開 API を指す。
        unsafe {
            let symbol = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
            (!symbol.is_null())
                .then(|| std::mem::transmute::<*mut libc::c_void, Preference>(symbol))
        }
    });
    // SAFETY: 上で得た関数は引数も事前条件もない。
    let steady = preference.is_some_and(|preference| unsafe { preference() }.as_bool());
    Caret {
        period: (!steady).then_some(Caret::PERIOD),
        ..Caret::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layer_follows_a_replaced_host_and_only_toggles_its_visibility() {
        let mut cursor = CursorLayer::default();
        let host = CALayer::new();
        let layer = cursor.attach(&host);
        assert!(layer.isHidden());
        assert_eq!(cursor.attach(&host), layer);
        assert_eq!(unsafe { host.sublayers() }.unwrap().count(), 1);
        let next = CALayer::new();
        assert_eq!(cursor.attach(&next), layer);
        assert_eq!(layer.superlayer().as_ref(), Some(&next));
        for lit in [true, true, false, true] {
            cursor.show(lit);
            assert_eq!(layer.isHidden(), !lit);
        }
    }

    #[test]
    fn the_system_preference_only_stops_the_blink() {
        let caret = system_caret();
        assert!(matches!(caret.period, None | Some(Caret::PERIOD)));
        assert_eq!(caret.idle, Some(Caret::IDLE));
    }
}
