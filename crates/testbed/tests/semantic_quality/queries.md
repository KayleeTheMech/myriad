# The judged queries of stage 1b

`queries.txt` holds 420 queries, version 1, one per line: `target language | kind | title | query`. The title is the
article's id (unique in the sampled corpus of `make search-quality`); no article text is stored.

## How they were made

1. 100 articles per language (en, de, fr) were drawn with a fixed seed (Python `random.seed(20261030)`) from the
   corpus pages with at least 1,500 characters of text and a title that is unique, not only digits and not a list.
2. For each article, Claude (an LLM) read the lead of the text and wrote one query that describes the subject as a
   person would who has forgotten the name: no title word and no obvious inflection of one. 300 `para` queries.
3. For the first 40 articles per language a second, cross-lingual query: English articles got a German (even
   position) or French (odd) query, German and French articles an English one. 120 `xl:LL` queries (`LL` is the
   query's language). Translations of title words are allowed here, since translating is the point.
4. The test (`paraphrase.rs`) prints every query that shares a word of four or more letters, or its first five
   letters, with the title. After the first run nine such queries were reworded. What remains is generic words
   (`division`, `série`, `parc`, `seit`) in four `para` queries and cognates in some `xl` queries.

The relevant page is the one article, nothing else: a query that also fits another article counts as a miss.

## Bias

- An LLM wrote the queries, from the article text, so they use the article's own vocabulary where a human would
  paraphrase more loosely, and they name entities (people, places, works) that a person who forgot the name might not
  remember. This favours lexical search through shared proper nouns and favours the embedding model, whose training
  data (distilled from an LLM-era corpus) resembles such descriptions. The size and direction of the net effect are
  unknown.
- The same model family wrote the queries as the one that tends to write the text the embedding model was trained on
  or distilled from; no human-written sample exists to compare with.
- The queries are descriptive and long (8 to 20 words); short keyword queries are not covered.
- Articles are Wikipedia's head: well-known, long, with many near-duplicates in other languages. Obscure pages are
  not covered.
- One author, one pass, no second judge: some queries may fit another article as well.
