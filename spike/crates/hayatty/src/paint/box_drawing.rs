//! 罫線は文字の送り幅を使わず、隣り合うセルで同じ座標に線を引く。

use super::Canvas;

/// この関数群で描く文字か。角丸は濃淡が要るので、別に描く。
pub(crate) fn handles(ch: u32) -> bool {
    matches!(ch, 0x2500..=0x256c | 0x2571..=0x257f)
}

/// 罫線を描く。ほかの文字には `false` を返す。まとめて渡せるのは、同じ横罫線が続く
/// 場合だけである。
pub(crate) fn paint(c: &mut impl Canvas, ch: char, cell: [i32; 4], cells: usize, ink: u32) -> bool {
    if let Some([x, y, w, h]) = thin(ch, cell, cells) {
        c.rect(x, y, w, h, 0, ink);
        return true;
    }
    handles(ch as u32) && c.box_drawing(ch, cell, cells, ink)
}

/// 細い直線は表に多いので、線の位置を求めずに矩形 1 つで描く。座標は `cell` と同じ単位。
pub(crate) fn thin(ch: char, [x, y, w, h]: [i32; 4], cells: usize) -> Option<[i32; 4]> {
    match ch {
        '─' => Some([x, y + h / 2, w * cells as i32, 1]),
        '│' => Some([x + w / 2, y, 1, h]),
        _ => None,
    }
}

pub(crate) fn horizontal(ch: char) -> bool {
    matches!(ch, '─' | '━' | '═' | '┄' | '┅' | '┈' | '┉' | '╌' | '╍')
}

/// セルの縦か横の 1 方向で、線を引く位置。単位は塗る矩形の座標と同じにする。
#[derive(Clone, Copy)]
pub(crate) struct Axis {
    start: i32,
    size: i32,
    // 細線の位置と太さ。細線どうしは、どの文字でもここでつながる。
    line: i32,
    weight: i32,
    heavy: i32,
    // 二重線の 1 本の太さと、細線の位置からの距離。
    rail: i32,
    offset: i32,
}

impl Axis {
    /// 論理座標の区間 `start..start + size` を `px` で移した位置。`width` はセルの幅で、
    /// 太線の太さと二重線の間隔を、縦横で同じ値から決める。
    pub(crate) fn new(start: i32, size: i32, width: i32, px: impl Fn(i32) -> i32) -> Self {
        let (from, line) = (px(start), px(start + size / 2));
        let weight = (px(start + size / 2 + 1) - line).max(1);
        let size = px(start + size) - from;
        // 倍率で丸める誤差を避け、離れた 2 点の間隔から長さを求める。
        let length = |n: i32| (px(start + 64 * n) - from + 32) / 64;
        // 2 本の間は `2 * offset - rail` 画素になる。
        let double = |rail: i32| (rail, length((width + 2) / 6).max((rail + 2) / 2));
        let (rail, offset) = Some(double(weight))
            .filter(|(rail, offset)| line + offset + rail < from + size)
            .unwrap_or_else(|| double(1));
        Self {
            start: from,
            size,
            line,
            weight,
            heavy: length((width / 4).max(2).min(width)).max(weight + 1),
            rail,
            offset,
        }
    }
    fn end(self) -> i32 {
        self.start + self.size
    }

    // 線種 1（細線）と 2（太線）の位置と太さ。
    fn stroke(self, arm: u8) -> (i32, i32) {
        if arm == 2 {
            (self.start + (self.size - self.heavy + 1) / 2, self.heavy)
        } else {
            (self.line, self.weight)
        }
    }
}

/// `cell` は、区間の何番目かを受け取り、そのセルの横と縦の位置を返す。同じ横罫線が続く
/// 場合だけ、2 個以上のセルをまとめて渡せる。描かない文字には `false` を返す。
pub(crate) fn draw(
    ch: char,
    cells: usize,
    cell: impl Fn(usize) -> [Axis; 2],
    mut rect: impl FnMut(i32, i32, i32, i32),
) -> bool {
    let [x, y] = cell(0);
    match ch {
        '─' | '━' | '═' => {
            let width = cell(cells - 1)[0].end() - x.start;
            if ch == '═' {
                for rail in [-y.offset, y.offset] {
                    rect(x.start, y.line + rail, width, y.rail);
                }
            } else {
                let (top, height) = y.stroke(if ch == '─' { 1 } else { 2 });
                rect(x.start, top, width, height);
            }
        }
        '│' | '┃' => {
            let (left, width) = x.stroke(if ch == '│' { 1 } else { 2 });
            rect(left, y.start, width, y.size);
        }
        '║' => {
            for rail in [-x.offset, x.offset] {
                rect(x.line + rail, y.start, x.rail, y.size);
            }
        }
        '┌'..='╋' | '╒'..='╬' | '╴'..='╿' => {
            let [left, right, up, down] = arms(ch);
            strokes([left, right, up, down], x, y, &mut rect);
            strokes([up, down, left, right], y, x, |a, b, u, v| rect(b, a, v, u));
        }
        '┄'..='┋' | '╌'..='╏' => {
            let vertical = matches!(ch, '┆' | '┇' | '┊' | '┋' | '╎' | '╏');
            let arm = if ch as u32 & 1 == 0 { 1 } else { 2 };
            for i in 0..cells {
                let [x, y] = cell(i);
                if vertical {
                    let (left, width) = x.stroke(arm);
                    dashes(ch, y, |top, height| rect(left, top, width, height));
                } else {
                    let (top, height) = y.stroke(arm);
                    dashes(ch, x, |left, width| rect(left, top, width, height));
                }
            }
        }
        '╱'..='╳' => {
            // セルは縦長。列ごとに斜線が通る範囲を塗り、四隅まで届かせる。
            for i in 0..x.size {
                let top = i * y.size / x.size;
                let height = (i + 1) * y.size / x.size - top;
                if ch != '╱' {
                    rect(x.start + i, y.start + top, 1, height);
                }
                if ch != '╲' {
                    rect(x.end() - 1 - i, y.start + top, 1, height);
                }
            }
        }
        _ => return false,
    }
    true
}

// 線と空白に最低 1 画素ずつ割り当てる。セルごとに描いても同じ位置に空白を残す。
fn dashes(ch: char, along: Axis, mut segment: impl FnMut(i32, i32)) {
    let count = match ch {
        '┄'..='┇' => 3,
        '┈'..='┋' => 4,
        _ => 2,
    }
    .min((along.size / 2).max(1));
    let gap = (along.size / count + 2) / 4;
    for i in 0..count {
        let start = i * along.size / count + gap / 2;
        let end = (i + 1) * along.size / count - (gap + 1) / 2;
        segment(along.start + start, end - start);
    }
}

// 左右に伸びる線を描く。上下の線も軸を入れ替えて同じ規則で描く。
fn strokes(
    [left, right, up, down]: [u8; 4],
    along: Axis,
    across: Axis,
    mut rect: impl FnMut(i32, i32, i32, i32),
) {
    if left == 0 && right == 0 {
        return;
    }
    if left.max(right) == 3 || up.max(down) == 3 {
        // 線の位置のずれと太さ。二重線でなければ、細線の位置と太さになる。
        let place = |double: bool, axis: Axis| {
            if double {
                (axis.offset, axis.rail)
            } else {
                (0, axis.weight)
            }
        };
        let (dx, crossing) = place(up.max(down) == 3, along);
        let (dy, height) = place(left.max(right) == 3, across);
        for rail in [-dy, dy] {
            let top = across.line + rail;
            // 二重線同士は曲がる側の線だけを内側で止め、交点の隙間を残す。
            // 片方が単線なら、貫通する線を切らずに枝を接続する。
            let turns = (rail < 0 && up != 0) || (rail > 0 && down != 0);
            if left != 0 && right != 0 && (!turns || dx == 0) {
                rect(along.start, top, along.size, height);
            } else {
                let reach = if turns || (up != 0 && down != 0) {
                    -dx
                } else {
                    dx
                };
                if left != 0 {
                    let end = along.line + reach + crossing;
                    rect(along.start, top, end - along.start, height);
                }
                if right != 0 {
                    let start = along.line - reach;
                    rect(start, top, along.end() - start, height);
                }
            }
            if dy == 0 {
                break;
            }
        }
        return;
    }

    let mut line = |start: i32, end: i32, arm: u8| {
        let (top, height) = across.stroke(arm);
        rect(start, top, end - start, height);
    };
    if left == right {
        line(along.start, along.end(), left);
    } else {
        // 角では直交する線の外縁まで延ばす。半罫線は中央で止める。
        let crossing = up.max(down);
        let (start, weight) = along.stroke(crossing);
        let end = if crossing == 0 {
            along.start + (along.size + 1) / 2
        } else {
            start + weight
        };
        if left != 0 {
            line(along.start, end, left);
        }
        if right != 0 {
            line(start, along.end(), right);
        }
    }
}
// 各方向（左、右、上、下）の線種。0 はなし、1 は細線、2 は太線、3 は二重線。
fn arms(ch: char) -> [u8; 4] {
    match ch {
        '┌' => [0, 1, 0, 1],
        '┍' => [0, 2, 0, 1],
        '┎' => [0, 1, 0, 2],
        '┏' => [0, 2, 0, 2],
        '┐' => [1, 0, 0, 1],
        '┑' => [2, 0, 0, 1],
        '┒' => [1, 0, 0, 2],
        '┓' => [2, 0, 0, 2],
        '└' => [0, 1, 1, 0],
        '┕' => [0, 2, 1, 0],
        '┖' => [0, 1, 2, 0],
        '┗' => [0, 2, 2, 0],
        '┘' => [1, 0, 1, 0],
        '┙' => [2, 0, 1, 0],
        '┚' => [1, 0, 2, 0],
        '┛' => [2, 0, 2, 0],
        '├' => [0, 1, 1, 1],
        '┝' => [0, 2, 1, 1],
        '┞' => [0, 1, 2, 1],
        '┟' => [0, 1, 1, 2],
        '┠' => [0, 1, 2, 2],
        '┡' => [0, 2, 2, 1],
        '┢' => [0, 2, 1, 2],
        '┣' => [0, 2, 2, 2],
        '┤' => [1, 0, 1, 1],
        '┥' => [2, 0, 1, 1],
        '┦' => [1, 0, 2, 1],
        '┧' => [1, 0, 1, 2],
        '┨' => [1, 0, 2, 2],
        '┩' => [2, 0, 2, 1],
        '┪' => [2, 0, 1, 2],
        '┫' => [2, 0, 2, 2],
        '┬' => [1, 1, 0, 1],
        '┭' => [2, 1, 0, 1],
        '┮' => [1, 2, 0, 1],
        '┯' => [2, 2, 0, 1],
        '┰' => [1, 1, 0, 2],
        '┱' => [2, 1, 0, 2],
        '┲' => [1, 2, 0, 2],
        '┳' => [2, 2, 0, 2],
        '┴' => [1, 1, 1, 0],
        '┵' => [2, 1, 1, 0],
        '┶' => [1, 2, 1, 0],
        '┷' => [2, 2, 1, 0],
        '┸' => [1, 1, 2, 0],
        '┹' => [2, 1, 2, 0],
        '┺' => [1, 2, 2, 0],
        '┻' => [2, 2, 2, 0],
        '┼' => [1, 1, 1, 1],
        '┽' => [2, 1, 1, 1],
        '┾' => [1, 2, 1, 1],
        '┿' => [2, 2, 1, 1],
        '╀' => [1, 1, 2, 1],
        '╁' => [1, 1, 1, 2],
        '╂' => [1, 1, 2, 2],
        '╃' => [2, 1, 2, 1],
        '╄' => [1, 2, 2, 1],
        '╅' => [2, 1, 1, 2],
        '╆' => [1, 2, 1, 2],
        '╇' => [2, 2, 2, 1],
        '╈' => [2, 2, 1, 2],
        '╉' => [2, 1, 2, 2],
        '╊' => [1, 2, 2, 2],
        '╋' => [2, 2, 2, 2],
        '╒' => [0, 3, 0, 1],
        '╓' => [0, 1, 0, 3],
        '╔' => [0, 3, 0, 3],
        '╕' => [3, 0, 0, 1],
        '╖' => [1, 0, 0, 3],
        '╗' => [3, 0, 0, 3],
        '╘' => [0, 3, 1, 0],
        '╙' => [0, 1, 3, 0],
        '╚' => [0, 3, 3, 0],
        '╛' => [3, 0, 1, 0],
        '╜' => [1, 0, 3, 0],
        '╝' => [3, 0, 3, 0],
        '╞' => [0, 3, 1, 1],
        '╟' => [0, 1, 3, 3],
        '╠' => [0, 3, 3, 3],
        '╡' => [3, 0, 1, 1],
        '╢' => [1, 0, 3, 3],
        '╣' => [3, 0, 3, 3],
        '╤' => [3, 3, 0, 1],
        '╥' => [1, 1, 0, 3],
        '╦' => [3, 3, 0, 3],
        '╧' => [3, 3, 1, 0],
        '╨' => [1, 1, 3, 0],
        '╩' => [3, 3, 3, 0],
        '╪' => [3, 3, 1, 1],
        '╫' => [1, 1, 3, 3],
        '╬' => [3, 3, 3, 3],
        '╴' => [1, 0, 0, 0],
        '╵' => [0, 0, 1, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 0, 1],
        '╸' => [2, 0, 0, 0],
        '╹' => [0, 0, 2, 0],
        '╺' => [0, 2, 0, 0],
        '╻' => [0, 0, 0, 2],
        '╼' => [1, 2, 0, 0],
        '╽' => [0, 0, 1, 2],
        '╾' => [2, 1, 0, 0],
        '╿' => [0, 0, 2, 1],
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(ch: char, w: i32, h: i32, count: usize) -> Vec<Vec<u8>> {
        let mut grid = vec![vec![b'.'; w as usize * count]; h as usize];
        // 原点から離れたセルでも、矩形はそのセルの内側だけを埋める。
        let cell = |i| {
            [
                Axis::new(13 + i as i32 * w, w, w, |n| n),
                Axis::new(17, h, w, |n| n),
            ]
        };
        assert!(draw(ch, count, cell, |x, y, dx, dy| {
            assert!(dx > 0 && dy > 0, "{ch}");
            let (x, y) = ((x - 13) as usize, (y - 17) as usize);
            for row in &mut grid[y..y + dy as usize] {
                row[x..x + dx as usize].fill(b'#');
            }
        }));
        grid
    }

    #[test]
    fn solid_rules_use_one_rectangle_per_stroke_for_the_whole_run() {
        for (ch, expected) in [('─', 1), ('━', 1), ('═', 2)] {
            let mut rectangles = 0;
            let cell = |i| {
                [
                    Axis::new(5 + i as i32 * 9, 9, 9, |n| n),
                    Axis::new(7, 18, 9, |n| n),
                ]
            };
            assert!(draw(ch, 400, cell, |x, _, w, _| {
                assert_eq!((x, w), (5, 3600));
                rectangles += 1;
            }));
            assert_eq!(rectangles, expected);
        }
    }

    #[test]
    fn horizontal_rules_keep_their_pattern_across_run_boundaries() {
        for ch in '─'..='╿' {
            assert_eq!(horizontal(ch), "─━═┄┅┈┉╌╍".contains(ch));
            if !horizontal(ch) {
                continue;
            }
            for w in 6..=14 {
                let cell = pixels(ch, w, 2 * w, 1);
                let run = pixels(ch, w, 2 * w, 9);
                for (row, span) in cell.iter().zip(run) {
                    assert_eq!(row.repeat(9), span, "{ch} {w}");
                }
            }
        }
    }

    #[test]
    fn neighbours_meet_at_the_same_pixels_at_every_size_and_scale() {
        for size in 10..=24 {
            let cw = (size * 3 + 2) / 5;
            for scale in [1f32, 1.25, 1.5, 1.75, 2.] {
                let px = |n: i32| (n as f32 * scale).round() as i32;
                // 倍率の端数が異なる位置で、同じ列と同じ行の罫線と比べる。
                for (col, row) in [(0, 0), (1, 1), (2, 3), (7, 2)] {
                    let (left, top) = (300 + col * cw, 94 + row * 2 * cw);
                    let cell = [Axis::new(left, cw, cw, px), Axis::new(top, 2 * cw, cw, px)];
                    let [x, y] = cell;
                    let paint = |ch: char| {
                        let mut grid = vec![vec![b'.'; x.size as usize]; y.size as usize];
                        assert!(draw(
                            ch,
                            1,
                            |_| cell,
                            |a, b, w, h| {
                                assert!(w > 0 && h > 0, "{ch}");
                                for line in &mut grid[(b - y.start) as usize..][..h as usize] {
                                    line[(a - x.start) as usize..][..w as usize].fill(b'#');
                                }
                            }
                        ));
                        grid
                    };
                    let label = format!("size {size}, scale {scale}, {col},{row}");
                    let horizontal = ['─', '━', '═'].map(paint);
                    let vertical = ['│', '┃', '║'].map(paint);
                    for (rules, double) in [(&horizontal, "═"), (&vertical, "║")] {
                        // 二重線は同じ太さの 2 本で、間が空いている。
                        let line: Vec<u8> = if double == "═" {
                            rules[2].iter().map(|row| row[0]).collect()
                        } else {
                            rules[2][0].clone()
                        };
                        let runs: Vec<_> = line.chunk_by(|a, b| a == b).collect();
                        let ink: Vec<_> = runs.iter().filter(|r| r[0] == b'#').collect();
                        assert_eq!(ink.len(), 2, "{double} {label}");
                        assert_eq!(ink[0].len(), ink[1].len(), "{double} {label}");
                    }
                    for ch in ('┌'..='╋').chain('╒'..='╬').chain('╴'..='╿') {
                        let grid = paint(ch);
                        let [left, right, up, down] = arms(ch).map(usize::from);
                        for (side, at) in [(left, 0), (right, x.size as usize - 1)] {
                            for (i, line) in grid.iter().enumerate() {
                                let pixel = if side == 0 {
                                    b'.'
                                } else {
                                    horizontal[side - 1][i][0]
                                };
                                assert_eq!(line[at], pixel, "{ch} {label}, x {at} y {i}");
                            }
                        }
                        for (side, at) in [(up, 0), (down, y.size as usize - 1)] {
                            if side == 0 {
                                assert!(grid[at].iter().all(|&p| p == b'.'), "{ch} {label}");
                            } else {
                                assert_eq!(grid[at], vertical[side - 1][0], "{ch} {label}");
                            }
                        }
                    }
                }
            }
        }
    }

    // 画素へ直接塗る描画先は、GDI と違って、はみ出した分を切り落とさない。
    #[test]
    fn strokes_stay_inside_the_cell_at_every_size_and_scale() {
        for size in 10..=24 {
            let w = (size * 3 + 2) / 5;
            for dpi in (96..=480).step_by(6) {
                let scale = dpi as f32 / 96.;
                let px = |n: i32| (n as f32 * scale).round() as i32;
                let rows = crate::app::RowGrid::new(2 * w, scale);
                for (col, row) in [(0, 0), (1, 1), (2, 3), (7, 2)] {
                    let top = crate::app::TOP + row * 2 * w;
                    let cell = [
                        Axis::new(300 + col * w, w, w, px),
                        Axis::new(top, 2 * w, w, |n| rows.device(n)),
                    ];
                    let [x, y] = cell;
                    for ch in ('─'..='╿').filter(|&ch| handles(ch as u32)) {
                        draw(
                            ch,
                            1,
                            |_| cell,
                            |left, top, w, h| {
                                assert!(
                                    w > 0
                                        && h > 0
                                        && (x.start..=x.end() - w).contains(&left)
                                        && (y.start..=y.end() - h).contains(&top),
                                    "{ch} size {size}, scale {scale}, {col},{row}"
                                );
                            },
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_junctions_keep_the_weight_and_gap_of_each_branch() {
        for (ch, rows) in [
            (
                '┡',
                "...##.. ...##.. ...##.. ...#### ...#### ...#... ...#...",
            ),
            (
                '╇',
                "...##.. ...##.. ...##.. ####### ####### ...#... ...#...",
            ),
            (
                '╒',
                "....... ....... ...#### ...#... ...#### ...#... ...#...",
            ),
            (
                '╓',
                "....... ....... ....... ..##### ..#.#.. ..#.#.. ..#.#..",
            ),
            (
                '╔',
                "....... ....... ..##### ..#.... ..#.### ..#.#.. ..#.#..",
            ),
            (
                '╟',
                "..#.#.. ..#.#.. ..#.#.. ..#.### ..#.#.. ..#.#.. ..#.#..",
            ),
            (
                '╠',
                "..#.#.. ..#.#.. ..#.### ..#.... ..#.### ..#.#.. ..#.#..",
            ),
            (
                '╪',
                "...#... ...#... ####### ...#... ####### ...#... ...#...",
            ),
            (
                '╬',
                "..#.#.. ..#.#.. ###.### ....... ###.### ..#.#.. ..#.#..",
            ),
        ] {
            assert_eq!(pixels(ch, 7, 7, 1).join(&b' '), rows.as_bytes(), "{ch}");
        }
    }

    #[test]
    fn half_rules_change_weight_at_the_middle() {
        let cell = pixels('╾', 8, 16, 1);
        assert_eq!(cell[7], b"####....");
        assert_eq!(cell[8], b"########");
    }

    #[test]
    fn dashes_and_diagonals_fit_the_cell() {
        for (ch, count) in [('╌', 2), ('╍', 2), ('┄', 3), ('┅', 3), ('┈', 4), ('┉', 4)]
        {
            let cell = pixels(ch, 12, 24, 1);
            assert_eq!(
                cell[12]
                    .chunk_by(|a, b| a == b)
                    .filter(|s| s[0] == b'#')
                    .count(),
                count
            );
        }
        for ch in ['╱', '╲', '╳'] {
            let cell = pixels(ch, 9, 18, 1);
            assert_eq!(cell[0][0] == b'#', ch != '╱');
            assert_eq!(cell[17][8] == b'#', ch != '╱');
            assert_eq!(cell[0][8] == b'#', ch != '╲');
            assert_eq!(cell[17][0] == b'#', ch != '╲');
        }
    }

    #[test]
    fn only_box_drawing_characters_except_rounded_corners_are_handled() {
        for ch in ('─'..='╿').chain(['a', '▀', '⣿']) {
            if matches!(ch, '╭'..='╰' | 'a' | '▀' | '⣿') {
                let cell = |_| [Axis::new(0, 9, 9, |n| n), Axis::new(0, 18, 9, |n| n)];
                assert!(!draw(ch, 1, cell, |_, _, _, _| panic!("{ch}")));
            } else {
                assert!(
                    pixels(ch, 9, 18, 1).iter().any(|row| row.contains(&b'#')),
                    "{ch}"
                );
            }
        }
    }
}
