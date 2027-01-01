/// The pages of one channel from its plan and a source of chunk words: chunks in plan order,
/// each placed at the plan's `first_word` of its page (the placement is checked, not
/// trusted), page lengths as planned. Shared by the server's demand route (words from the
/// session cache) and the browser (words from its own cache), so the two cannot pack
/// differently.
pub fn assemble_pages<'a>(
    plan: &palace_core::gpu::PortableChunkPlan,
    words_for: impl Fn(u32) -> Option<&'a [u32]>,
) -> Result<Vec<Vec<u32>>, String> {
    let mut pages: Vec<Vec<u32>> = plan
        .page_words()
        .iter()
        .map(|words| Vec::with_capacity(*words as usize))
        .collect();
    for chunk in plan.chunks() {
        let words = words_for(chunk.chunk_index)
            .ok_or_else(|| format!("chunk {} is planned but not available", chunk.chunk_index))?;
        let expected = chunk
            .logical_xyz
            .iter()
            .map(|&extent| extent as usize)
            .product::<usize>();
        if words.len() != expected {
            return Err(format!(
                "chunk {} has {} words, its logical extent needs {expected}",
                chunk.chunk_index,
                words.len()
            ));
        }
        let page = pages.get_mut(chunk.page as usize).ok_or_else(|| {
            format!(
                "chunk {} is planned into page {}, beyond the plan",
                chunk.chunk_index, chunk.page
            )
        })?;
        if page.len() != chunk.first_word as usize {
            return Err(format!(
                "chunk {} is placed at word {} but the page holds {}",
                chunk.chunk_index,
                chunk.first_word,
                page.len()
            ));
        }
        page.extend_from_slice(words);
    }
    for (page, &planned) in pages.iter().zip(plan.page_words()) {
        if page.len() != planned as usize {
            return Err(format!(
                "page holds {} words, the plan says {planned}",
                page.len()
            ));
        }
    }
    Ok(pages)
}
