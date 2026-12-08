//! 桌面项的纯布局与选择规则。无 Win32 依赖，可直接单测。

/// 一项在屏幕上的矩形，单位为逻辑像素。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    pub index: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 列表视图的列：每列从上到下排满再起下一列。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    pub x: f32,
    pub width: f32,
    pub rows: usize,
}

/// 按名字排序，目录在前；比较不区分大小写。桌面项现在由 shell 枚举后自行排序，
/// 这个纯函数保留给布局排序的单测使用。
#[cfg(test)]
pub fn sort_items(items: &mut [(String, bool)]) {
    items.sort_by(|(a, a_dir), (b, b_dir)| {
        b_dir.cmp(a_dir).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });
}

/// 计算列表视图的瓦片位置。列宽取该列最长名字实测宽度，带下限。
pub fn list_layout(
    names: &[String],
    area: (f32, f32),
    icon: f32,
    row_height: f32,
    row_gap: f32,
    margin: f32,
    column_gap: f32,
    min_width: f32,
    measure: impl Fn(&str) -> f32,
) -> (Vec<Tile>, Vec<Column>) {
    let step = row_height + row_gap;
    let rows = ((area.1 - 2.0 * margin) / step).max(1.0) as usize;
    let text_x = icon + 6.0;
    let padding = 8.0;
    let mut tiles = Vec::with_capacity(names.len());
    let mut columns = Vec::new();
    let mut x = margin;
    let mut offset = 0usize;
    while offset < names.len() {
        let end = (offset + rows).min(names.len());
        let widest = names[offset..end]
            .iter()
            .map(|name| measure(name))
            .fold(0.0_f32, f32::max);
        let width = (widest + text_x + padding).max(min_width);
        let rows_here = end - offset;
        columns.push(Column {
            x,
            width,
            rows: rows_here,
        });
        for (row, index) in (offset..end).enumerate() {
            tiles.push(Tile {
                index,
                x,
                y: margin + row as f32 * step,
                width,
                height: row_height,
            });
        }
        x += width + column_gap;
        offset = end;
    }
    (tiles, columns)
}

/// 命中测试：返回点所在的项序号。
pub fn hit_test(tiles: &[Tile], point: (f32, f32)) -> Option<usize> {
    tiles
        .iter()
        .find(|tile| {
            point.0 >= tile.x
                && point.0 < tile.x + tile.width
                && point.1 >= tile.y
                && point.1 < tile.y + tile.height
        })
        .map(|tile| tile.index)
}

/// 方向键移动：列表里 Down 走一行，Right 进入下一列。
pub fn move_index(current: usize, rows_per_column: usize, count: usize, key: Move) -> usize {
    if count == 0 {
        return 0;
    }
    let current = current.min(count - 1);
    let target = match key {
        Move::Left => current.saturating_sub(rows_per_column),
        Move::Right => (current + rows_per_column).min(count - 1),
        Move::Up => current.saturating_sub(1),
        Move::Down => (current + 1).min(count - 1),
    };
    target.min(count - 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_puts_directories_first_and_ignores_case() {
        let mut items = vec![
            ("zeta.txt".into(), false),
            ("alpha".into(), true),
            ("Beta.txt".into(), false),
            ("Alpha.txt".into(), false),
        ];
        sort_items(&mut items);
        assert_eq!(
            items,
            vec![
                ("alpha".into(), true),
                ("Alpha.txt".into(), false),
                ("Beta.txt".into(), false),
                ("zeta.txt".into(), false)
            ]
        );
    }

    #[test]
    fn list_fills_a_column_before_starting_the_next() {
        let names = vec!["a.txt".into(), "bb.txt".into(), "ccc.txt".into()];
        let measure = |name: &str| name.len() as f32 * 6.0;
        let (tiles, columns) = list_layout(&names, (800.0, 70.0), 16.0, 22.0, 2.0, 8.0, 16.0, 110.0, measure);
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].x, 8.0);
        assert_eq!(columns[0].rows, 2);
        assert_eq!(columns[1].x, 8.0 + 110.0 + 16.0);
        assert_eq!(tiles.len(), 3);
        assert_eq!((tiles[0].x, tiles[0].y), (8.0, 8.0));
        assert_eq!((tiles[1].x, tiles[1].y), (8.0, 32.0));
        assert_eq!((tiles[2].x, tiles[2].y), (134.0, 8.0));
    }

    #[test]
    fn column_width_follows_longest_name_in_that_column() {
        let names = vec!["a".into(), "long file name.txt".into(), "b".into()];
        let measure = |name: &str| name.len() as f32 * 6.0;
        let (_, columns) = list_layout(&names, (800.0, 70.0), 16.0, 22.0, 2.0, 8.0, 16.0, 110.0, measure);
        assert_eq!(columns[0].width, 18.0 * 6.0 + 22.0 + 8.0);
        // 第二列只有一个短名字，回落到下限。
        assert_eq!(columns[1].width, 110.0);
    }

    #[test]
    fn hit_and_arrow_movement_follow_list_rules() {
        let names = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        let (tiles, _) = list_layout(&names, (800.0, 70.0), 16.0, 22.0, 2.0, 8.0, 16.0, 110.0, |_| 30.0);
        assert_eq!(hit_test(&tiles, (10.0, 10.0)), Some(0));
        assert_eq!(hit_test(&tiles, (10.0, 34.0)), Some(1));
        assert_eq!(hit_test(&tiles, (140.0, 10.0)), Some(2));
        assert_eq!(hit_test(&tiles, (2000.0, 10.0)), None);
        assert_eq!(move_index(0, 2, 4, Move::Down), 1);
        assert_eq!(move_index(0, 2, 4, Move::Right), 2);
        assert_eq!(move_index(3, 2, 4, Move::Right), 3);
        assert_eq!(move_index(0, 2, 4, Move::Up), 0);
    }
}
