## Implementation notes

The renderer preserves **bold**, *italic*, `inline code`, [links](https://example.com), and inline math such as $\alpha_i^2$ and $e^{-x}$ while wrapping prose at the pane width.

$$
\sigma = \sqrt{\frac{1}{N} \sum_{i=1}^{N} (x_i - \mu)^2}
$$

```rust
use std::collections::HashMap;

fn summarize(items: &[usize]) -> HashMap<usize, usize> {
    let mut counts = HashMap::new();
    for &item in items {
        *counts.entry(item).or_insert(0) += 1;
    }
    counts
}
```

```mermaid
flowchart LR
    Input[Input] --> Normalize[Normalize]
    Normalize --> Index[Index]
    Index --> Search[Search]
    Search --> Render[Render]
```

- A plain list item with enough text to exercise wrapping in a normal chat pane.
- Another item with `code` and a second sentence that makes the paragraph wrap.

> A quoted note with additional prose so the renderer keeps applying quote styling across line boundaries.

