//! Win32 客户区命中测试。系统边框负责缩放，画面和可见按钮以外的区域用于拖动。

use super::{chrome_bar_height_for_window, MirrorInputHandler};

fn inside_round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
        return false;
    }
    let dx = (r - x.min(w - x)).max(0.0);
    let dy = (r - y.min(h - y)).max(0.0);
    dx * dx + dy * dy <= r * r
}

impl MirrorInputHandler {
    /// 复用控制栏按钮编号，30 表示拖窗，只有 -1 能发给手机。尺寸、坐标和半径均为物理像素。
    pub(in super::super) fn windows_target(
        &self,
        x: f32,
        y: f32,
        size: [f32; 2],
        rect: [f32; 4],
        radii: [f32; 4],
    ) -> i32 {
        let [left, top, width, height] = rect;
        let dx = x - left;
        let dy = y - top;
        if (0.0..height).contains(&dy) {
            // 与 mirror.wgsl 的 sd_rounded_box4 一致，顺序为左上、右上、左下、右下。
            let corner = usize::from(dx > width * 0.5) + 2 * usize::from(dy > height * 0.5);
            return if inside_round_rect(dx, dy, width, height, radii[corner]) {
                -1
            } else {
                30
            };
        }
        if self.chrome_anim <= 0.25 {
            return 30;
        }
        // 逆变换着色器上下栏的滑动偏移，透明圆角不能误触底部导航键。
        let [win_w, win_h] = size;
        let bar = chrome_bar_height_for_window(win_h);
        let slide = (1.0 - self.chrome_anim) * bar * 0.58;
        let shell_y = if y < top { y - slide } else { y + slide };
        let x0 = (left - 2.0).max(0.0);
        let y0 = (top - bar).max(0.0);
        let w = (left + width + 2.0).min(win_w) - x0;
        let h = (top + height + bar).min(win_h) - y0;
        let radius = (w.min(h) * 0.055).clamp(18.0, 38.0);
        if !inside_round_rect(x - x0, shell_y - y0, w, h, radius) {
            return 30;
        }
        Self::hit_test_chrome_with_rect(x, shell_y, win_w, win_h, rect, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_letterbox_and_clipped_corners_drag_without_stealing_visible_controls() {
        let mut input = MirrorInputHandler::new("fixture", Default::default());
        let target = |input: &MirrorInputHandler, x, y| {
            input.windows_target(
                x,
                y,
                [600.0, 800.0],
                [52.0, 60.0, 496.0, 680.0],
                [32.0, 0.0, 0.0, 32.0],
            )
        };
        for (x, y) in [
            (51.0, 400.0),
            (548.0, 400.0),
            (300.0, 5.0),
            (300.0, 790.0),
            (54.0, 62.0),
            (546.0, 738.0),
            (51.0, 781.0),
        ] {
            assert_eq!(target(&input, x, y), 30);
        }
        assert_eq!(target(&input, 52.0, 400.0), -1);
        assert_eq!(target(&input, 547.0, 60.0), -1);
        assert_eq!(target(&input, 526.0, 40.0), 10);
        assert_eq!(target(&input, 300.0, 760.0), 1);
        input.chrome_anim = 0.5;
        assert_eq!(target(&input, 300.0, 775.0), 30);
        assert_eq!(target(&input, 300.0, 749.0), 1);
        input.chrome_anim = 0.0;
        assert_eq!(target(&input, 526.0, 40.0), 30);
        assert_eq!(target(&input, 300.0, 760.0), 30);
    }
}
