//! Parse a 1-based inclusive page selection such as `1,3-5,7-`.

use crate::pdf::PdfError;

/// Resolve `spec` against a document of `page_count` pages.
///
/// Returns sorted, unique 0-based indices in document order. Out-of-range
/// pages, page 0, inverted ranges, and malformed tokens are errors.
pub(crate) fn parse_page_selection(spec: &str, page_count: usize) -> Result<Vec<usize>, PdfError> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(invalid("empty selection"));
    }

    let mut selected = vec![false; page_count];
    for raw in spec.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(invalid("empty item in list"));
        }
        let (start, end) = parse_item(token, page_count)?;
        for page in start..=end {
            selected[page - 1] = true;
        }
    }

    let indices: Vec<usize> = selected
        .iter()
        .enumerate()
        .filter_map(|(i, keep)| (*keep).then_some(i))
        .collect();
    if indices.is_empty() {
        return Err(invalid("empty selection"));
    }
    Ok(indices)
}

fn parse_item(token: &str, page_count: usize) -> Result<(usize, usize), PdfError> {
    if let Some((left, right)) = token.split_once('-') {
        if left.contains('-') || right.contains('-') {
            return Err(invalid(&format!("malformed range `{token}`")));
        }
        let start = parse_page_number(left.trim(), token)?;
        let end = if right.trim().is_empty() {
            if start > page_count {
                return Err(out_of_range(start, page_count));
            }
            page_count
        } else {
            parse_page_number(right.trim(), token)?
        };
        if start > end {
            return Err(invalid(&format!("range `{token}` starts after it ends")));
        }
        check_in_range(start, page_count)?;
        check_in_range(end, page_count)?;
        Ok((start, end))
    } else {
        let page = parse_page_number(token, token)?;
        check_in_range(page, page_count)?;
        Ok((page, page))
    }
}

fn parse_page_number(text: &str, token: &str) -> Result<usize, PdfError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(&format!("malformed page `{token}`")));
    }
    let page: usize = text
        .parse()
        .map_err(|_| invalid(&format!("page number `{text}` is too large")))?;
    if page == 0 {
        return Err(invalid("page numbers are 1-based"));
    }
    Ok(page)
}

fn check_in_range(page: usize, page_count: usize) -> Result<(), PdfError> {
    if page > page_count {
        Err(out_of_range(page, page_count))
    } else {
        Ok(())
    }
}

fn out_of_range(page: usize, page_count: usize) -> PdfError {
    let noun = if page_count == 1 { "page" } else { "pages" };
    invalid(&format!(
        "page {page} is out of range (document has {page_count} {noun})"
    ))
}

fn invalid(message: &str) -> PdfError {
    PdfError::InvalidPages(message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_pages_ranges_open_ends_and_lists() {
        assert_eq!(parse_page_selection("2", 5).unwrap(), vec![1]);
        assert_eq!(parse_page_selection("3-5", 5).unwrap(), vec![2, 3, 4]);
        assert_eq!(parse_page_selection("4-", 5).unwrap(), vec![3, 4]);
        assert_eq!(parse_page_selection("1-", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_page_selection("1,3-5", 5).unwrap(), vec![0, 2, 3, 4]);
        assert_eq!(
            parse_page_selection(" 5, 1 , 3-4 ", 5).unwrap(),
            vec![0, 2, 3, 4]
        );
        assert_eq!(parse_page_selection("2-2", 3).unwrap(), vec![1]);
        assert_eq!(parse_page_selection("1,1,2-3,3", 3).unwrap(), vec![0, 1, 2]);
    }

    #[test]
    fn rejects_empty_malformed_and_inverted_specs() {
        for spec in [
            "", "  ", ",", "1,", ",1", "1,,2", "abc", "1-2-3", "1--2", "-3", "1-a",
        ] {
            let err = parse_page_selection(spec, 5).unwrap_err();
            assert!(err.to_string().starts_with("pages:"), "{spec:?} -> {err}");
        }
        let doubled = parse_page_selection("1--2", 5).unwrap_err().to_string();
        assert!(doubled.contains("malformed"), "{doubled}");
        let inverted = parse_page_selection("5-3", 5).unwrap_err().to_string();
        assert!(inverted.contains("starts after it ends"), "{inverted}");
        let zero = parse_page_selection("0", 5).unwrap_err().to_string();
        assert!(zero.contains("1-based"), "{zero}");
        let zero_range = parse_page_selection("0-2", 5).unwrap_err().to_string();
        assert!(zero_range.contains("1-based"), "{zero_range}");
    }

    #[test]
    fn rejects_out_of_range_pages() {
        let err = parse_page_selection("6", 5).unwrap_err().to_string();
        assert!(err.contains("page 6 is out of range"), "{err}");
        assert!(err.contains("5 pages"), "{err}");
        let closed = parse_page_selection("1-6", 5).unwrap_err().to_string();
        assert!(closed.contains("page 6 is out of range"), "{closed}");
        let open = parse_page_selection("6-", 5).unwrap_err().to_string();
        assert!(open.contains("page 6 is out of range"), "{open}");
        let one = parse_page_selection("2", 1).unwrap_err().to_string();
        assert!(one.contains("1 page"), "{one}");
        let huge = parse_page_selection("999999999999999999999", 5)
            .unwrap_err()
            .to_string();
        assert!(huge.contains("too large"), "{huge}");
    }
}
