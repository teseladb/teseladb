//! A table of text: a row of headers and rows of cells between lines of `+`, `-` and `|`, each column as wide
//! as its widest cell. It is how a batch is shown to a person and how tests compare batches.

use std::fmt;

mod width;
mod width_tables;

use width::text_width;

/// A cell of the table: the lines of its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cell {
    lines: Vec<String>,
}

impl Cell {
    /// A cell with a text, which may have several lines.
    pub(crate) fn new(content: impl ToString) -> Self {
        Self { lines: content.to_string().split('\n').map(str::to_string).collect() }
    }
}

/// A table with or without a header.
#[derive(Debug, Clone, Default)]
pub(crate) struct Table {
    header: Option<Vec<Cell>>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    /// A table with nothing in it.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Sets the row of headers.
    pub(crate) fn set_header(&mut self, cells: Vec<Cell>) {
        self.header = Some(cells);
    }

    /// Adds a row under the ones there are.
    pub(crate) fn add_row(&mut self, cells: Vec<Cell>) {
        self.rows.push(cells);
    }
}

impl Table {
    /// The header, when there is one, and the rows under it.
    fn all_rows(&self) -> impl Iterator<Item = &Vec<Cell>> {
        self.header.iter().chain(&self.rows)
    }

    /// The width of each column: that of the widest line of its cells, and one at the least.
    fn widths(&self) -> Vec<usize> {
        let columns = self.all_rows().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![1; columns];
        for row in self.all_rows() {
            for (width, cell) in widths.iter_mut().zip(row) {
                let widest = cell.lines.iter().map(|line| text_width(line)).max().unwrap_or(0);
                *width = (*width).max(widest);
            }
        }
        widths
    }
}

/// A line of the border: a `+` at each corner and between columns, and `-` over each column and its margins.
fn write_border(f: &mut fmt::Formatter<'_>, widths: &[usize]) -> fmt::Result {
    f.write_str("+")?;
    for (column, width) in widths.iter().enumerate() {
        if column > 0 {
            f.write_str("+")?;
        }
        write!(f, "{:-<1$}", "", width + 2)?;
    }
    f.write_str("+")
}

/// The lines of a row: as many as its tallest cell has, each cell from its left with a space on either side.
fn write_row(f: &mut fmt::Formatter<'_>, row: &[Cell], widths: &[usize]) -> fmt::Result {
    // A cell that is missing takes a line, as an empty one does.
    let lines_of = |column| row.get(column).map_or(1, |cell: &Cell| cell.lines.len());
    let height = (0..widths.len()).map(lines_of).max().unwrap_or(0);
    for line in 0..height {
        f.write_str("\n|")?;
        for (column, width) in widths.iter().enumerate() {
            // A row with fewer cells than the table has columns, and a cell with fewer lines, are blank there.
            let text =
                row.get(column).and_then(|cell| cell.lines.get(line)).map_or("", String::as_str);
            write!(f, " {text}{:1$} |", "", width - text_width(text))?;
        }
    }
    Ok(())
}

impl fmt::Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let widths = self.widths();
        write_border(f, &widths)?;
        if let Some(header) = &self.header {
            write_row(f, header, &widths)?;
            f.write_str("\n")?;
            write_border(f, &widths)?;
        }
        for row in &self.rows {
            write_row(f, row, &widths)?;
        }
        f.write_str("\n")?;
        write_border(f, &widths)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{Cell, Table};

    fn row(cells: &[&str]) -> Vec<Cell> {
        cells.iter().map(Cell::new).collect()
    }

    fn lines(table: &Table) -> Vec<String> {
        table.to_string().split('\n').map(str::to_string).collect()
    }

    #[test]
    fn a_column_is_as_wide_as_its_widest_cell() {
        let mut table = Table::new();
        table.set_header(row(&["id", "name"]));
        table.add_row(row(&["1", "ada"]));
        table.add_row(row(&["20", ""]));

        let expected = [
            "+----+------+",
            "| id | name |",
            "+----+------+",
            "| 1  | ada  |",
            "| 20 |      |",
            "+----+------+",
        ];
        assert_eq!(lines(&table), expected);
    }

    #[test]
    fn a_table_with_nothing_is_its_two_borders() {
        assert_eq!(Table::new().to_string(), "++\n++");
    }

    #[test]
    fn a_table_without_rows_or_without_a_header_has_the_lines_of_what_it_has() {
        let mut headed = Table::new();
        headed.set_header(row(&["a", "bc"]));
        assert_eq!(lines(&headed), ["+---+----+", "| a | bc |", "+---+----+", "+---+----+"]);

        let mut bare = Table::new();
        bare.add_row(row(&["x"]));
        bare.add_row(row(&["yz"]));
        assert_eq!(lines(&bare), ["+----+", "| x  |", "| yz |", "+----+"]);
    }

    #[test]
    fn a_cell_of_several_lines_makes_its_row_as_tall() {
        let mut table = Table::new();
        table.set_header(row(&["name\nUtf8", "n"]));
        table.add_row(row(&["one\n\nthree", "1"]));

        let expected = [
            "+-------+---+",
            "| name  | n |",
            "| Utf8  |   |",
            "+-------+---+",
            "| one   | 1 |",
            "|       |   |",
            "| three |   |",
            "+-------+---+",
        ];
        assert_eq!(lines(&table), expected);
    }

    #[test]
    fn a_row_with_fewer_cells_is_filled_and_an_empty_column_is_one_wide() {
        let mut table = Table::new();
        table.set_header(row(&["a", "", "c"]));
        table.add_row(row(&["1"]));
        table.add_row(row(&[]));
        table.add_row(row(&["1", "", "3", "4"]));

        let expected = [
            "+---+---+---+---+",
            "| a |   | c |   |",
            "+---+---+---+---+",
            "| 1 |   |   |   |",
            "|   |   |   |   |",
            "| 1 |   | 3 | 4 |",
            "+---+---+---+---+",
        ];
        assert_eq!(lines(&table), expected);
    }

    #[test]
    fn a_character_is_as_wide_as_a_terminal_draws_it() {
        let mut table = Table::new();
        table.add_row(row(&["é€", "x"]));
        // An emoji and an ideogram take two columns each; an accent of its own takes none.
        table.add_row(row(&["🚀", "日本"]));
        table.add_row(row(&["e\u{301}", "ｗ"]));

        let expected = [
            "+----+------+",
            "| é€ | x    |",
            "| 🚀 | 日本 |",
            "| e\u{301}  | ｗ   |",
            "+----+------+",
        ];
        assert_eq!(lines(&table), expected);
    }
}
