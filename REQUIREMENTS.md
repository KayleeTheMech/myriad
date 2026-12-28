# Requirements

What Collective of Myriads is meant to do. Older references to "the README" as the requirement mean this file.

Decentralized Search, Crawling, Filtering and Tagging

Local Index, federated with other Indices.

Shared Bloom Filters for avoiding SEO/AI Slop and search improvements.

## Requirements Plan:

- Backend components written in Rust.
- Frontend components minimize Javascript? Best mostly HTML + CSS

Decentralized and federated:

- the search index is decentralized and federated
- Decentralized and federated subscription service for bloom filters to mark for e.g. bias in URLs (like shinigami eyes)
  and enable filtering of search results based on custom user filters
- there are several ways these bloom filters should be able to be used:
    - they add a label to a source
        - the filter can prevent adding this source to the index: for example SEO or AI generated results
        - the filter can disfavor this result (e.g. low quality source, propaganda channel, transphobia)
        - the filter can favor a result (e.g. credible source: for example wikipedia, trusted research institution)
            - favored results come first: every favored result among the top 1,000 ranked results is shown before
              any result that is not favored
            - a result favored by several filters ranks higher than one favored by a single filter: the factors of
              all filters that favor or disfavor it multiply
        - plain informative (government source)

### Backend Components:

- local search index service
- local web-crawler service that feeds the local search index on a pre-determined bandwidth limit
- a search engine that works on the local index with subscribed filters + is able to send out decentralized queries to
  other indices

### Frontend Components:

- a search interface that connects to the local search engine
    - regular old search query page
    - it displays results
    - it displays subscribed filters next to results
    - enables fast tagging of webpages as belonging into a filter OR do not belong into a filter
    - enables configuring whether this search should disfavor or favor a certain result
- a firefox plugin that enables quick additions to filters (like shinigami eyes)

# Requirement questions:

## Purpose and Scope

### Who is the user:

- first myself and friends
- in principle, it should be able to scale to the general public
    - scale means the costs should not increase faster than linearly with the number of nodes (for everyone involved,
      including central nodes that host filters or provide discovery).
    - best case: costs increase 1/ (n^g) (g larger 1) for the central nodes the more nodes connect peer to peer with
      each other and self-organize index partition and duplication
- loose communities should be able to form and also be able to insulate themselves from hostile influences (FIMI
  threats - e.g. russia, usa right wing - scan https://www.disinfo.eu/ for inspiration)

### What to index

- The internet at large, but also private internal network documents

### What is the primary value:

1) make web-search independent and useful again from hyperscaler control
2) indexed private network documents are not allowed to be queried or shared externally and get their own index

   Ranking of remaining values:
3) improved discovery of community and independent contributors content
4) anti-slop and anti-SEO quality
5) bias labeling where users may join together to train filters for bias labeling
6) privacy control let the user be aware others will be able to know their search query
    - mitigation steps:
        - let them control the topic they are primarily indexing
        - give them the option to enrich their index with somewhat more general queries from other nodes with similar
          topics)
7) resilience: able to function on fractured networks (data center got bombed for example)

### Out of scope for M1:

- user accounts generally - but a login may still be required to fetch a certificate to use with filter plugins etc.
- maps is interesting and should be a future option but needs to integrate into other open-source tools (openstreetmap)
- image and video search beyond their offered text description is secondary and shouldn't be attempted right now
- completely out of scope are LLMs or emails

### First languages to work:

The languages I speak.

- english
- german
- french

### Success criteria:

#### It works test scenario
Node definition: A full installation of all backend component, crawler, index, search engine
Web-server definition: a host that serves n webpages n > 1000.
Fully federated meaning: 
    - independent crawling based on user configuration, preferences, biases
    - a query entered in 1 search node can retrieve local results as well results only included in another federated node

Feature test setup:
    - 3 fully federated search nodes interacting
    - test data set: 10 webservers
        - 3 of those webservers host reduced sets of the german, french and english wikipedia. reduced means a value between 0.1-1% of articles
        - 2 web server hosts mocked news articles with advertisement (different mocked newspapers each with their own bias)
        - 1 web server hosts mocked blogs
        - 2 web servers hosting shared useful webpages and SEO slop
        - 2 remaining web servers aggressively try to push mocked SEO slop into the index

It works when sufficient training on the bloom filter can reliably* distinguish between the trustworthy instances and the hostile instances. Mixed web-servers should remain discoverable, however pages marked as slop should not enter the index. 
* reliably:
    - content on pure slop web servers should be 100% excluded from the index (pooled) (full N.tld domain block) - come up with a rule that N.tld domains receiving e.g. 99% slop labels while only e.g. 1% a genuinely useful label get culled (parameters need to be configurable - including sample size start with a 100)
    - content on mixed servers exclude the specifically marked slop pages, while remaining results suffer a configurable adjacency penalty
    - false positives are in the nature of bloom filters and can't be avoided
Training rounds for bloom filters:
    - take the shinigami eyes filter for wikipedia results if possible?
    - at least a 1000 tagged pages per filter
#### MVP M1:
Feature test pass and I can run this one my laptop ThinkPad P14s to query crawl the real web starting from the english/german wikipedia. 
I want to start using it to find results on wikipedia, programming language and related documentation, etcetera.
I can host this for friends and I can give it friendly developers who also want a working search.

## Technical Details

### Architecture

- Service means a single dockerized binary executable
- Target platform for experimentation ThinkPad P14s (Arch Linux), MacBook Pro, best case should be able to be hosted on
  a Raspberry Pi 3+ with an optimized OS (config options to adjust RAM, Bandwidth, disk requirements for each service)

### Code Style

- M1 will be made by claude code
- code should be human readable, testable and vettable
    - don't mix styles, frameworks, libraries (find a common set - for example don't mix json encoders among the
      different backend components)
    - minimal abstractions, abstract only when it makes the code actually easier to read and significantly easier to
      test
    - don't overengineer unnecessary
    - backend components are allowed to share a common library

## Governance and delivery

### Design questions and filter policy

- for now I am the sole developer, if this is successful a maintainer group should make design decisions
- loose communities should be able to form around trusted nodes that maintain policy, take heavy inspiration from
  Shinigami eyes here - take into account that vulnerable groups (e.g. trans people) have specific threat actors that
  will try to attack the ability of the community to govern filter content (e.g. TERFs or other conservative activists)
- Regarding protocol you can take inspiration from BitTorrent and Mastodon
- regarding search itself you can take inspiration what's publicly known about past Google search prior to around 2016
- yacy is an example of a failed federated search

Order of delivery:
- The interesting question is going to be regarding filters and shared user bloom filter training
- M1 is described as the test scenario and my local use case
