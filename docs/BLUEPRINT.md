
# VaultDB — Project Blueprint

## 1. About this document

This document describes the vision, purpose, architectural principles and anticipated capabilities of VaultDB.

It is descriptive rather than prescriptive. It represents our current understanding of the project and is intended to provide direction during its development, not to constitute an immutable technical specification.

Implementation decisions may change as we gain experience with the software, discover limitations in existing technologies, encounter real-world use cases or identify simpler and more effective solutions.

Development should be empirical and incremental. Whenever possible, architectural decisions should be validated through working software rather than through theoretical analysis alone.

## 2. Project vision

VaultDB is a filesystem-native, Markdown-backed database service that operates over an Obsidian-compatible vault.

Its purpose is to make an ordinary directory tree of documents and other files behave like a queryable database without making it cease to be an ordinary directory tree.

VaultDB combines several complementary ways of accessing information:

- Structured database queries.
- Full-text search.
- Queries over document structure.
- Document and asset metadata queries.
- Relationship and graph queries.
- Potentially, semantic search.
- Programmatic document creation and modification.
- Efficient access by AI agents through the Model Context Protocol (MCP).

Its fundamental architectural principle is:

**The vault is the database. Everything else is infrastructure for accessing it.**

VaultDB does not import the contents of a vault into a separate authoritative database. It may construct internal databases, indexes, caches and other derived representations to facilitate efficient access, but the original files remain the authoritative source of information.

VaultDB should not require Obsidian to be installed. An Obsidian vault is, for the purposes of VaultDB, a directory tree following certain document and linking conventions.

Obsidian, VaultDB, text editors, synchronization software, revision-history systems and AI agents are independent participants operating over a common information substrate.

None of them should have exclusive ownership of the information.

## 3. Motivation

Conventional database-backed applications tend to store information in formats that depend on the continued availability of particular software, database engines and application-specific infrastructure.

Even where the database engine is open source, its stored representation may not be conveniently accessible, editable, distributable or understandable without that engine and its associated tools.

This becomes particularly problematic when the information represents a substantial investment of human effort.

An extensively documented inventory, a personal knowledge base, a scientific observation archive or a historical research collection may remain useful for decades, far beyond the anticipated lifetime of the software originally used to manage it.

VaultDB seeks to separate the longevity of information from the longevity of the software that manages it.

Markdown documents offer an attractive foundation because they are:

- Human-readable.
- Human-editable.
- Machine-readable.
- Independent of proprietary applications.
- Easily copied and distributed.
- Easily synchronized.
- Compatible with ordinary filesystem tools.
- Suitable for version control.
- Capable of combining structured and unstructured information.
- Capable of referencing images, documents and other assets.

Obsidian already provides a rich environment for viewing, editing, linking and organizing such documents.

VaultDB complements Obsidian by providing the database capabilities needed by applications and AI agents.

## 4. Initial use case: Wherzdat

Wherzdat, an inventory and object-location management application, is expected to be the first application built on top of VaultDB.

A detailed inventory represents a considerable investment of time and effort. Individual inventory records may contain structured properties, photographs, observations, maintenance histories, technical specifications, personal commentary and relationships to other objects.

It is desirable that this information remain independently accessible, even if Wherzdat itself is no longer available.

With VaultDB, an inventory item can be represented as an ordinary Markdown document.

For example, a document at `Inventory/Adapters/USB-C to HDMI.md` might contain:

    ---
    type: inventory-item
    name: USB-C to HDMI adapter
    manufacturer: UGREEN
    category: adapters
    location: "[[Drawer B03]]"
    quantity: 2
    tags:
      - usb-c
      - hdmi
      - video
    collections:
      - inventory
      - portable-equipment
    ---

    # USB-C to HDMI adapter

    Supports 4K at 60 Hz.

    One unit has a slightly damaged connector but is
    still functional.

    ![[UGREEN-HDMI-adapter.jpg]]

This document is simultaneously:

- A structured database record.
- A human-readable inventory note.
- A full-text searchable document.
- An editable Obsidian note.
- A node in a network of relationships.
- A container for references to photographs and other files.

Wherzdat can expose a specialized inventory-management interface while Obsidian provides an unrestricted alternative for viewing and editing the underlying information.

Wherzdat will serve as an empirical development driver for VaultDB, exposing real requirements and limitations as both projects evolve.

However, VaultDB must not become specific to inventory management.

## 5. Potential application domains

VaultDB is intended to provide general-purpose infrastructure suitable for applications such as:

- Inventory management.
- Asset management.
- Equipment maintenance.
- Personal knowledge management.
- Scientific observations.
- Historical research.
- Bibliographic databases.
- Software project documentation.
- Personal collections.
- Photographic archives.
- Document management.
- AI-assisted research.
- Agentic workflows.
- Organizational knowledge bases.

These applications share a common characteristic: their information benefits from combining structured properties with richer supporting narratives, relationships and multimedia assets.

VaultDB should accommodate these requirements without imposing a universal application-level data model.

## 6. The vault as the authoritative data store

A VaultDB instance operates over a directory tree known as the vault.

The vault may contain:

- Markdown documents.
- Directories and subdirectories.
- Images.
- PDF documents.
- Audio and video files.
- Spreadsheets.
- Source code.
- Configuration files.
- Agent instructions.
- Scripts.
- Arbitrary other files.

VaultDB should discover and index the entire directory tree, subject to configurable exclusions.

Markdown documents receive additional interpretation because their frontmatter, document structure, text and relationships contain information that can be queried.

Other files remain first-class objects within VaultDB and may be queried through their filesystem properties and available format-specific metadata.

A directory does not need to be prepared, imported or converted before it can become a VaultDB vault.

An existing directory tree is already a potential database.

## 7. Document identity

VaultDB identifies a document by its path relative to the vault root.

A mandatory immutable document identifier is neither required nor desirable.

For example:

    Inventory/Available/Raspberry Pi 4.md

and:

    Inventory/Discarded/Raspberry Pi 4.md

represent different document addresses, even if their contents are identical.

The location of a document within the directory hierarchy may itself convey information.

Moving a document may therefore change its meaning without changing its contents.

VaultDB distinguishes between:

- **Document identity:** The vault-relative path.
- **Document revision:** A representation of the current file contents, typically a content hash.
- **Document continuity:** A possible association between successive versions or locations of a document, inferred from filesystem events or revision history.

Content hashes may help identify clean file moves or duplicate documents. They must not be interpreted as globally unique document identifiers.

Applications are free to introduce their own identifiers through frontmatter properties.

For example, Wherzdat may use inventory numbers, serial numbers or QR-code identifiers. These are application-level concepts rather than VaultDB primitives.

## 8. Directory structure, tags and collections

VaultDB should recognize three complementary classification mechanisms.

### 8.1. Directories

The filesystem hierarchy provides a natural physical and hierarchical organization of documents and other files.

Directory membership and ancestry should be queryable.

A directory move or rename may alter the indexed interpretation of every affected document, even when their contents remain unchanged.

### 8.2. Tags

Obsidian-compatible tags provide flexible, overlapping classifications.

VaultDB should understand tags represented in YAML frontmatter as well as tags expressed through supported Markdown conventions.

### 8.3. Collections

A conventional frontmatter property named `collections` may be used to assign a document to one or more logical collections.

For example:

    collections:
      - inventory
      - conference-equipment
      - portable-equipment

Collections provide explicit logical membership independent of physical directory organization.

A document may belong to multiple collections or to none.

Collection membership should not require a separate authoritative catalogue.

Definitions, descriptions or documentation of collections may themselves be ordinary Markdown documents.

The precise representation of directories, tags and collections within the query interface will be determined during development.

## 9. YAML frontmatter

YAML frontmatter provides the principal mechanism for associating structured properties with Markdown documents.

VaultDB should discover properties dynamically.

There should be no mandatory global schema and no requirement to declare a property before using it.

An application can introduce a new property simply by adding it to relevant documents.

For example:

    max_power_w: 100

Documents that do not contain this property need not be modified.

The appearance of a new property should not require a conventional database schema migration.

### 9.1. Property structure

VaultDB should preserve the meaningful structure of YAML frontmatter, including:

- Scalar values.
- Lists.
- Nested mappings.
- Null values.

The absence of a property, an explicitly empty value, an explicit null and a failed interpretation should be distinguishable where relevant.

VaultDB should preserve unknown properties and should not require all documents in a collection to share an identical structure.

### 9.2. Late typing and contextual interpretation

Scalar properties should generally be treated as textual information whose interpretation depends on the context in which they are used.

Rather than requiring the type of a property to be established when information is stored, VaultDB should allow that type to be determined when the information is queried.

For example, the following values:

    resistance: 1000

    resistance: "1k"

    resistance: "1 kΩ"

    resistance: "1000 ohms"

may all be interpreted as an electrical resistance of 1000 ohms.

In a textual context, however, their original representations remain distinct.

This approach may be described as late typing or contextual typing.

VaultDB should provide mechanisms for interpreting scalar values as numbers, dates, durations, physical quantities and other domain-specific values.

Conversions may be explicit or implicit where the context is sufficiently unambiguous.

Ambiguous or unsuccessful conversions must have well-defined behaviour and must not silently produce misleading results.

Conversion mechanisms should be deterministic and reproducible.

AI agents may help develop conversion functions, but ordinary query execution should not depend on asking an AI model to interpret each individual property.

### 9.3. Optional application schemas

Applications may impose additional constraints on their own document collections.

Wherzdat, for example, might require inventory records to contain a name and a valid quantity.

Such constraints are not intrinsic to the storage format.

VaultDB may eventually provide optional schema-validation facilities, but the absence of a required property must not make an otherwise valid Markdown document inaccessible.

The vault remains unrestricted even when individual applications adopt stricter conventions.

## 10. Markdown document structure

VaultDB should understand Markdown as more than an opaque text field.

It should parse and index relevant structural elements, potentially including:

- Frontmatter.
- Heading hierarchies.
- Sections.
- Paragraphs.
- Lists.
- Task lists.
- Code blocks.
- Tables.
- Tags.
- Wikilinks.
- Conventional Markdown links.
- Embedded documents.
- Embedded images and other assets.
- Supported Obsidian-specific syntax.

Structural information should be associated with its source location within the document where practical.

This may enable clients to retrieve particular sections, tasks, paragraphs or other elements without retrieving the entire document.

For example, an AI agent might query:

- All incomplete tasks across active software projects.
- All sections entitled `Outstanding issues`.
- All references made by a collection of research notes.
- All documents containing a particular kind of embedded asset.

VaultDB should implement or integrate the Markdown parsing and structural indexing facilities needed to support such operations.

The degree of structural granularity should evolve in response to real application and agentic requirements.

## 11. Full-text search

VaultDB should provide full-text search over the textual contents of Markdown documents.

Rather than reinventing established search-engine technology, VaultDB should investigate integrating an existing full-text search engine.

Such an engine may provide capabilities including:

- Keyword search.
- Phrase search.
- Boolean search.
- Relevance ranking.
- Stemming.
- Fuzzy matching.
- Language-aware indexing.
- Search-result excerpts.

Full-text search should complement structured and structural queries.

For example, an inventory query might restrict its results to documents belonging to the `inventory` collection whose descriptions mention Raspberry Pi.

Where practical, text search results should retain enough information about the associated document and source location to enable efficient retrieval.

Semantic search based on embeddings may eventually be provided as an additional facility.

Any embedding or semantic search index must remain a derived representation of the authoritative documents.

## 12. Files, attachments and metadata

Non-Markdown files are independently queryable assets.

Initially, VaultDB should be able to expose relevant filesystem information, including:

- Vault-relative path.
- Filename.
- Extension.
- Parent directory.
- File size.
- Available timestamps.
- Content hash.

Additional metadata may be extracted from supported file formats.

Examples include:

- Image dimensions.
- EXIF metadata.
- Audio duration.
- Video resolution and frame rate.
- PDF page count and document properties.

VaultDB should not be required to perform deep semantic interpretation of every supported file format.

More elaborate interpretation can be accomplished through Markdown annotations.

## 13. Unwrapping and annotating files

A non-Markdown file can be enriched by creating one or more Markdown documents that describe, extract or interpret its contents.

This process may be referred to as unwrapping.

For example:

- A PDF document may be unwrapped into Markdown files containing extracted text organized by chapters or sections.
- An image may be unwrapped into a Markdown description produced by a human or AI vision model.
- An audio recording may be unwrapped into a transcription.
- A video may be unwrapped into a collection of timestamped observations, descriptions or transcripts.
- A spreadsheet may be accompanied by Markdown documents describing its contents or documenting analytical results.

An annotation might contain:

    ---
    type: image-annotation
    source: "[[ESP32-board.jpg]]"
    source_hash: "sha256:..."
    tags:
      - electronics
      - microcontroller
    ---

    The image shows an ESP32 development board with
    a USB connector and two rows of GPIO pins.

    ![[ESP32-board.jpg]]

These annotations are ordinary documents and therefore inherit VaultDB's structured, textual, structural and relationship-query capabilities.

A source hash may be included to identify the revision of the source file from which the annotation was derived.

If that source changes, VaultDB or an application can identify annotations that may have become outdated.

Annotations may be produced by:

- Human users.
- AI agents.
- External processing tools.
- Automated extraction pipelines.
- Application-specific scripts.

VaultDB need not perform these transformations itself.

Multiple annotations of the same source file may coexist.

Automatically generated annotations and human-authored interpretations may represent valuable information in their own right. They must not be automatically discarded merely because the source file changes.

## 14. Relationships and links

VaultDB should adopt Obsidian-compatible linking conventions as its principal relationship mechanism.

A frontmatter property such as:

    location: "[[Drawer B03]]"

may represent a relationship between an inventory item and a document describing its physical location.

Links within the Markdown body may provide additional relationships.

VaultDB should understand, where practical:

- Wikilinks.
- Aliased wikilinks.
- Path-qualified wikilinks.
- Conventional relative Markdown links.
- Links to sections and blocks.
- Document embeds.
- Attachment references.
- Backlinks.

The original textual representation of a link should be preserved separately from its resolved target.

VaultDB should make resolved, unresolved and ambiguous references distinguishable.

A broken link is not necessarily an error. It may represent a relationship to a document that has not yet been created.

VaultDB should not impose universal relational-style referential integrity.

Applications may adopt stricter relationship conventions or use validation tools to detect inconsistencies.

Document moves and renames may require link updates. VaultDB should coexist with Obsidian's link-management facilities and relevant external tools rather than require an incompatible relationship system.

More advanced graph-query capabilities may evolve from the indexed relationships.

## 15. Query model

VaultDB should provide a general-purpose query interface capable of combining information derived from:

- Directory structure.
- Filesystem metadata.
- YAML properties.
- Tags.
- Collections.
- Markdown structure.
- Full-text content.
- Links and relationships.
- Attachment metadata.
- Contextual conversion functions.

A SQL or SQL-like query language is a promising possibility, but the exact query language and dialect are not yet established.

An illustrative structured query is:

    SELECT name, location, quantity
    FROM documents
    WHERE type = 'inventory-item'
      AND category = 'adapters';

Another might aggregate quantities across storage locations:

    SELECT location, SUM(quantity)
    FROM documents
    WHERE type = 'inventory-item'
    GROUP BY location;

A context-aware query might interpret electrical resistance:

    SELECT name, resistance
    FROM documents
    WHERE AS_RESISTANCE(resistance, 'ohm') > 470;

These examples illustrate the intended capabilities rather than define mandatory syntax.

VaultDB may expose virtual relations corresponding to different derived representations of the vault:

| Relation | Potential contents |
|---|---|
| `files` | Files and filesystem metadata |
| `directories` | Directory structure |
| `documents` | Markdown documents and properties |
| `sections` | Document sections and heading hierarchies |
| `tasks` | Markdown task-list entries |
| `links` | References and relationships |
| `attachments` | Non-Markdown assets |
| `conflicts` | Unresolved modification conflicts |

The division into relations, the representation of heterogeneous properties and the handling of structured YAML values remain implementation questions.

The query engine should support filtering, sorting, aggregation, grouping and combining different kinds of indexed information.

## 16. Internal database and indexing engines

VaultDB may make use of existing embedded databases, search engines and other indexing technologies.

Candidates for investigation include:

- DuckDB.
- SQLite.
- Established full-text search engines.
- Graph-oriented indexes.
- Vector search engines.

It is not necessary for a single engine to fulfil every requirement.

Different technologies may be used for structured queries, textual search, document metadata and relationships.

Conversely, we may discover that a single embedded engine can fulfil most of these requirements satisfactorily.

The choice of internal engine should be guided by practical experimentation.

A fundamental requirement is that internal databases and indexes must not become authoritative repositories of application data.

If an indexing engine is replaced, its successor should be able to reconstruct the required information directly from the vault.

The internal representation is an implementation detail.

## 17. Document modification

VaultDB should be a writable database service rather than solely a read-only indexing system.

Clients should be able to request operations such as:

- Creating a document.
- Retrieving a document.
- Modifying frontmatter properties.
- Adding or removing list elements.
- Modifying the Markdown body.
- Modifying particular sections.
- Creating or updating links.
- Moving or renaming files.
- Managing attachments.
- Deleting files.

Whether these operations are expressed through SQL, dedicated document APIs or a combination of mechanisms remains open.

VaultDB should perform targeted modifications wherever practical.

A change to one frontmatter property should not unnecessarily rewrite the entire document.

Particular care should be taken to preserve unrelated content, including:

- YAML comments.
- Property ordering.
- Formatting.
- Unknown properties.
- Manually written Markdown.
- Embedded assets.
- Obsidian-specific syntax.
- Existing encoding and line-ending conventions where practical.

VaultDB must respect the document as a human-authored artefact.

Round-trip editing of YAML and Markdown deserves specific investigation during development.

## 18. External editors and optimistic concurrency

Obsidian, text editors, synchronization tools, Git and AI agents may modify files independently of VaultDB.

VaultDB should assume that external modification is a normal condition of its operating environment.

It should not require exclusive ownership of the vault.

However, the expected use case is that simultaneous modifications to the same documents are relatively uncommon.

VaultDB should therefore employ optimistic concurrency control rather than attempt to optimize for large numbers of concurrent writers.

### 18.1. Revision verification

When VaultDB reads a document that may subsequently be modified, it should retain or expose a revision representation, typically based on a content hash.

Before applying a modification, VaultDB should verify that the current document matches the expected revision.

File modification times and other inexpensive metadata may be used to optimize preliminary checks.

Content hashes provide a stronger basis for revision verification.

Updates should be represented as changes or diffs rather than as unconditional replacements of the entire document.

### 18.2. Changes to documents

VaultDB may support both textual and structural modifications.

A textual modification describes changes to the Markdown source.

A structural modification describes operations on properties or document elements.

For example, changing `quantity` from 2 to 3 is a structural modification that may remain compatible with an unrelated change to a paragraph in the document body.

If a document has changed since it was originally read, VaultDB may reload it, wait briefly where appropriate and attempt to reapply or merge the proposed changes.

Where the changes are compatible, the operation may still succeed.

Where the same information has been changed incompatibly, the update should fail.

Retries should be bounded. VaultDB should not repeatedly attempt an operation indefinitely while an external application is actively modifying the document.

### 18.3. Conflict preservation

When a proposed modification cannot be applied safely, VaultDB may preserve the proposed document as a separate conflict copy.

For example:

    USB-C Adapter.md
    USB-C Adapter.conflict.20261213T192501Z.md

This allows a human user or an AI agent to inspect both versions and resolve the conflict manually.

A conflict copy should not ordinarily participate in normal application queries as though it were an independent, successfully created record.

VaultDB should make conflicts discoverable and distinguishable.

The original operation must be reported as unsuccessful.

A failed modification must never masquerade as a successful modification.

## 19. Operating-system file locking

VaultDB should investigate and use native operating-system file-locking mechanisms wherever practical.

The objective is to minimize opportunities for concurrent modification during critical operations.

For a transaction involving multiple existing documents, an anticipated sequence is:

1. Acquire appropriate locks on the affected documents.
2. Verify their current content hashes.
3. Confirm that the proposed modifications remain applicable.
4. Apply the modifications.
5. Update the internal indexes.
6. Release the locks.

Locks may be acquired in a deterministic order to reduce the possibility of deadlocks between cooperating processes.

The capabilities and guarantees of native file locking differ between operating systems and filesystems.

Windows provides mechanisms for restricting subsequent access to open files. Linux and other Unix-like environments commonly provide advisory locking, which depends on cooperation from other processes.

Editors that save documents by replacing files rather than modifying them in place introduce additional considerations.

VaultDB should experimentally investigate its interactions with:

- Obsidian.
- Ordinary text editors.
- Git.
- Syncthing and other synchronization tools.
- External scripts.
- AI agents.
- Other VaultDB processes.
- Local and network-mounted filesystems.

VaultDB should provide the strongest practical consistency guarantees available in its operating environment.

It should not expend disproportionate engineering effort attempting to defend against arbitrary external applications that disregard locking and consistency requirements.

Operational environments that permit incompatible uncontrolled modifications may ultimately require system administration policies to ensure consistency.

The capabilities and limitations of each supported environment should be documented.

## 20. Transactions

VaultDB should support transactions for its own clients.

A transaction may involve changes to several Markdown documents or other files.

VaultDB-initiated writes should generally be serialized at the vault level, particularly in early implementations.

The intended semantics are that cooperating VaultDB clients should not observe partially committed VaultDB transactions.

A possible transaction mechanism may involve:

- Acquiring the relevant locks.
- Validating the expected revisions of affected files.
- Preparing all proposed modifications.
- Maintaining a durable transaction journal.
- Applying the filesystem changes.
- Verifying the results.
- Updating and publishing the corresponding index state.
- Marking the transaction as committed.
- Releasing the locks.

The journal may enable recovery following an interruption or application crash.

Native file locking alone does not provide atomic multi-file replacement or recovery from an interrupted transaction. These requirements should be investigated independently.

VaultDB should distinguish between:

- Transactional consistency for VaultDB clients.
- Consistency for cooperating external applications.
- The guarantees that can realistically be provided to uncontrolled external filesystem readers and writers.

Unconditional filesystem-wide atomic visibility is not assumed to be available.

The exact transaction implementation should be developed through experimentation.

VaultDB should favour correctness and recoverability over high write throughput.

## 21. Cooperative locking protocol

VaultDB should consider documenting a standard cooperative locking protocol for external applications and AI agents.

Initially, this may consist of a vault-wide write lock.

The protocol should define concepts such as:

- Lock acquisition.
- Lock ownership.
- Lock release.
- Waiting and retry behaviour.
- Detection and recovery of abandoned locks.
- Interaction with VaultDB transactions.

An external agent may then participate in the vault's consistency mechanisms even when modifying files directly rather than through the VaultDB API.

The cooperative locking protocol should supplement native operating-system locking where useful.

It must not be assumed that Obsidian or arbitrary external editors will automatically participate.

Fine-grained locking may be introduced if justified by actual application requirements.

## 22. Synchronization and external changes

VaultDB should operate independently of the mechanism by which files arrive in or change within the vault.

Changes may originate from:

- Obsidian.
- Git.
- Syncthing.
- Obsidian Sync.
- Ordinary file copying.
- External scripts.
- Other applications.
- AI agents.

VaultDB should detect and reconcile such changes with its internal indexes.

A combination of mechanisms may be employed:

- Filesystem notifications.
- Periodic directory scans.
- File modification times.
- File sizes.
- Content hashes.

Filesystem notifications are an optimization rather than a complete source of truth.

Periodic reconciliation should compensate for notifications that are missed, combined or otherwise unavailable.

VaultDB must consider operations including:

- File creation.
- File modification.
- File deletion.
- File moves.
- Directory creation and deletion.
- Directory moves.
- Changes to linked documents.
- Changes to attachment metadata.

The validity of a query may depend on documents that were not present when an earlier version of the query was executed.

VaultDB should therefore account for changes to the relevant indexed population, not merely changes to previously returned documents.

Where an operation detects stale dependencies, VaultDB may refresh the necessary indexes and rerun the operation.

Excessive concurrent changes may result in an explicit failure rather than unlimited retries.

## 23. Query freshness and consistency

VaultDB's anticipated applications do not generally require sub-millisecond updates.

A delay of several seconds, or potentially up to a minute, in reflecting external filesystem changes may be entirely acceptable.

VaultDB should distinguish between ordinary indexed queries and operations requiring fresher information.

Potential consistency policies include:

- Querying the current index.
- Querying an index with an acceptable maximum age.
- Refreshing relevant indexes before querying.
- Retrieving current filesystem contents.
- Performing revision-verified modifications.

Index generations may provide a useful mechanism for identifying coherent indexed states.

Query results could potentially include information about the index generation and its freshness.

Successful VaultDB-initiated modifications should normally be visible to subsequent queries by VaultDB clients without waiting for the ordinary external synchronization interval.

The intended model is eventual consistency for uncontrolled external changes and read-your-writes consistency for VaultDB-initiated operations.

The implementation should favour simplicity, predictable behaviour and correctness over unnecessary optimization.

## 24. Application-specific functions and extensibility

VaultDB should be extensible through application-specific functions and scripts.

The organization of such extensions may follow conventions similar to the way Obsidian users organize scripts and plugins.

A possible convention is:

    Scripts_VaultDB/
        resistance.py
        capacitance.py
        dimensions.py
        historical_dates.py

The directory name and scripting language are illustrative.

Potential extension capabilities include:

- Contextual type conversion.
- Physical unit conversion.
- Property validation.
- Domain-specific classification.
- Computed properties.
- Metadata extraction.
- Custom query operations.
- Additional file-format interpretation.

An electronics application might provide functions for interpreting component values such as `4k7`, `4R7` and `100 nF`.

A historical research application might provide functions for interpreting historical dates or periods.

Scripts may be developed by human users or AI agents.

They should be inspectable, portable and capable of travelling alongside the data they serve.

The existence of a script within a vault must not automatically authorize its execution.

VaultDB should provide an explicit mechanism for trusting or enabling executable extensions.

The scripting interface, extension architecture, execution environment and registration mechanisms remain implementation questions.

A comprehensive extension framework is not a prerequisite for the initial implementation.

## 25. MCP as a first-class interface

The Model Context Protocol should be considered a first-class interface for VaultDB.

AI agents can already access a vault by reading files directly. However, that approach becomes increasingly inefficient as the amount and complexity of information grow.

VaultDB should allow agents to discover, filter and retrieve relevant information without opening large numbers of unrelated documents.

Potential MCP capabilities include:

- Discovering vault contents and structure.
- Discovering document properties.
- Discovering collections and tags.
- Performing structured queries.
- Performing full-text searches.
- Retrieving individual documents.
- Retrieving specific sections or structural elements.
- Exploring links and backlinks.
- Retrieving attachment metadata.
- Creating documents.
- Updating properties.
- Updating document contents.
- Managing files.
- Discovering modification conflicts.
- Discovering agent-oriented documentation.

Optional semantic search may also be exposed through MCP.

The names, granularity and schemas of MCP tools should be determined through practical experience.

The MCP interface should use the same underlying query, modification and consistency mechanisms as other VaultDB interfaces.

It must not constitute a separate data subsystem.

## 26. Agentic instructions and workflows

A vault may contain not only the information that AI agents work on, but also instructions describing how that work should be performed.

These instructions should generally be stored as ordinary Markdown documents.

For example:

    AGENTS/
        Inventory maintenance.md
        Weekly inventory audit.md
        Image annotation.md
        Document classification.md

An instruction document may contain:

    ---
    type: agent-instructions
    collections:
      - agents
      - inventory-maintenance
    ---

    # Weekly inventory audit

    Identify inventory items with unknown locations
    or missing photographs.

    Execute the following query:

        SELECT path, name, location
        FROM documents
        WHERE type = 'inventory-item'
          AND location IS NULL;

    Inspect the resulting documents.

    Do not invent missing information. Prepare a list
    of items requiring human attention.

VaultDB need not interpret or execute these instructions itself.

Its responsibility is to make them discoverable and accessible to authorized agents.

Possible discovery conventions include:

- A conventional `AGENTS/` directory.
- A dedicated collection.
- A document-type property.
- A hidden directory such as `.agents/`.
- Configurable combinations of these mechanisms.

VaultDB should not automatically exclude all hidden directories from indexing. Some may contain meaningful agent-oriented information.

This approach enables an agent to prepare a workflow that may later be discovered and performed by another agent.

The participating agents need not use the same model, provider or software framework.

Instructions remain independently readable and editable.

Discovery of an instruction document does not, by itself, establish its authority or grant permission to execute its contents.

Agentic clients are responsible for deciding which discovered instructions they are authorized to follow.

VaultDB should provide the infrastructure for agentic collaboration without becoming an agent orchestration platform.

## 27. Security and trust boundaries

VaultDB is intended to operate as a trusted infrastructure service.

A VaultDB client will generally have access comparable to that of a user or AI agent with direct access to the vault filesystem.

VaultDB should not initially implement a complex document-level authorization system.

Applications requiring restricted access should implement the corresponding restrictions in their own API or business-logic layer.

For example:

    Wherzdat users
           |
           v
    Wherzdat application API
    Authentication and authorization
           |
           v
    VaultDB
           |
           v
    Vault filesystem

Different applications may impose different business rules over the same vault.

However, basic service-level security remains necessary.

VaultDB should:

- Prevent unauthorized access outside the vault root.
- Establish explicit policies for symbolic links and similar filesystem mechanisms.
- Protect internal operational files from ordinary document modifications.
- Prevent query interfaces from unintentionally enabling arbitrary operating-system command execution.
- Require explicit decisions concerning executable extensions.
- Avoid unintended exposure of the service to external networks.

A network interface should preferably default to local access, with remote access requiring explicit configuration.

Access to an exposed VaultDB service should be considered broadly equivalent to access to the underlying data directory.

The precise network authentication and deployment mechanisms remain open.

## 28. One instance, one vault

A VaultDB instance operates over exactly one vault root.

Multiple vaults should be served by multiple VaultDB instances.

For example:

    VaultDB instance A
        Root: /data/Vaults/Inventory
        Port: 7401

    VaultDB instance B
        Root: /data/Vaults/Research
        Port: 7402

    VaultDB instance C
        Root: /data/Vaults/Projects
        Port: 7403

The port numbers are illustrative.

This model provides:

- Unambiguous relative document paths.
- Isolated relationship resolution.
- Clearly scoped locks and transactions.
- Independent index management.
- Independent configuration.
- Straightforward deployment.

VaultDB does not need to provide native cross-vault queries.

If cross-vault federation becomes useful, it can be implemented by a higher-level client or independently developed service.

## 29. VaultDB operational files

VaultDB should maintain a clear distinction between its own operational files and the useful information stored in the vault.

Its operational files may include:

- Derived database files.
- Search indexes.
- Caches.
- Parsed document representations.
- Embedding indexes.
- File-change tracking information.
- Logs.
- Locks.
- Transaction journals.

These files should be grouped within an identifiable directory or a consistently named set of directories.

For example:

    MyVault/
        Inventory/
        Projects/
        Attachments/
        AGENTS/
        Scripts_VaultDB/
        .obsidian/
        .vaultdb/
            index/
            cache/
            logs/
            locks/
            transactions/

Alternatively, the operational directory may reside outside the vault.

Keeping derived indexes outside the vault may be particularly useful in synchronized environments, where each VaultDB instance can maintain its own indexes without synchronizing large or transient binary files.

VaultDB should know which files and directories belong exclusively to its operation.

The user must be able to identify and manually remove those files when VaultDB is no longer required, following a clean shutdown or appropriate transaction recovery.

Uninstalling the VaultDB application does not necessarily imply automatically deleting its operational data.

User-authored scripts, annotations, agent instructions and other meaningful documents are not disposable merely because they relate to VaultDB.

VaultDB should not assume ownership of those files.

Any configuration necessary to preserve important user-authored conventions should be distinguishable from rebuildable index state.

## 30. Revision history

Revision history should be treated as an infrastructure component independent of VaultDB.

A history mechanism may be used collaboratively by:

- VaultDB.
- Obsidian.
- External editors.
- AI agents.
- Synchronization tools.
- Other applications.

Git is a promising candidate and deserves investigation.

VaultDB may potentially integrate with an existing user-managed Git repository or use a separately managed history repository over the same working tree.

Any such arrangement must account for interactions between multiple repositories and ensure that their internal metadata is appropriately isolated.

Revision history may provide:

- Access to previous document versions.
- Recovery of deleted documents.
- Investigation of conflicting changes.
- Auditing of modifications.
- Grouping of related changes.
- Historical analysis.

Revision-history files must remain distinguishable from disposable VaultDB indexes and caches.

VaultDB should not require revision history to operate.

Users should be able to preserve their revision history when removing or replacing VaultDB.

The ownership, organization and deletion of that history should be governed separately.

## 31. Architectural overview

The conceptual architecture can be represented as follows:

    Wherzdat       AI agents       Other applications
        |              |                    |
        +--------------+--------------------+
                       |
               Programmatic interfaces
               Query API / MCP / SDK
                       |
                       v
                    VaultDB
        +----------------------------------+
        | Query processing                 |
        | Contextual property interpretation|
        | Full-text search                 |
        | Markdown structural indexing     |
        | Relationship indexing            |
        | File metadata indexing           |
        | Document operations              |
        | Transactions and concurrency     |
        | Extension mechanisms             |
        +----------------------------------+
                       |
               Derived internal indexes
                       |
                       v
        +----------------------------------+
        | The authoritative vault          |
        |                                  |
        | Markdown documents               |
        | Images and attachments           |
        | Directories                      |
        | Scripts and instructions         |
        | Annotations and extracted text   |
        +----------------------------------+
                       ^
                       |
        +--------------+--------------------+
        |              |                    |
     Obsidian      Text editors        Other tools

Synchronization and revision-history services operate alongside this architecture.

This diagram describes conceptual responsibilities rather than mandatory internal software components.

Several responsibilities may ultimately be fulfilled by the same implementation component.

## 32. Implementation considerations

The following implementation decisions remain deliberately open:

- Programming language.
- Internal query engine.
- Query language and dialect.
- Full-text search engine.
- Markdown parsing library.
- YAML round-trip editing mechanisms.
- Relationship-indexing representation.
- Content-hashing algorithms.
- Native locking abstraction.
- Transaction implementation.
- Filesystem-watching mechanisms.
- Script execution environment.
- Programmatic API.
- Network protocol.
- SDK availability.
- MCP tool design.
- Deployment and packaging.
- Supported operating systems and filesystems.

These decisions should be guided by the project's architectural principles and actual application requirements.

Where established libraries or engines adequately fulfil a responsibility, VaultDB should favour integration over unnecessary reinvention.

At the same time, no technology should be selected merely because it is conventional for database-backed applications.

The distinctive characteristics of VaultDB's storage model should guide those choices.

## 33. Empirical investigations

Certain aspects of VaultDB deserve focused experimental investigation before committing to particular implementation strategies.

These include:

### 33.1. Structured querying

Determine how effectively candidate database engines can query dynamically discovered, heterogeneous YAML properties without imposing a rigid schema.

### 33.2. Contextual conversion

Experiment with deterministic conversion of textual values into numbers, dates, durations, physical quantities and domain-specific representations.

### 33.3. Lossless document modification

Investigate libraries and techniques for updating YAML properties and Markdown sections while preserving unrelated document content and formatting.

### 33.4. Markdown and Obsidian compatibility

Evaluate the handling of headings, tasks, tags, wikilinks, embedded assets and other relevant document conventions.

### 33.5. Filesystem locking

Investigate native locking behaviour on supported operating systems and filesystems, particularly in the presence of applications that replace files during save operations.

### 33.6. Transaction recovery

Experiment with interrupted multi-file updates, durable journals, conflict detection and recovery procedures.

### 33.7. Synchronization

Test index reconciliation against changes introduced by Git, Syncthing, Obsidian, external editors and direct filesystem operations.

### 33.8. Full-text search

Evaluate existing search engines for relevance, language support, indexing performance, integration complexity and resource consumption.

### 33.9. Agentic access

Use real AI-agent workflows to evaluate the usefulness and granularity of the MCP interface.

These investigations may take place at different stages of development.

They need not all be concluded before a useful version of VaultDB can be produced.

## 34. Minimum usable implementation

The initial objective should be to produce a genuinely usable database service that can support the early development of Wherzdat.

A provisional minimum implementation may include:

1. Opening a directory as a vault.
2. Recursively discovering files and directories.
3. Parsing YAML frontmatter.
4. Parsing relevant Markdown structure.
5. Indexing filesystem metadata.
6. Discovering document properties dynamically.
7. Performing structured queries.
8. Performing full-text searches.
9. Retrieving documents and indexed information.
10. Creating and modifying Markdown documents.
11. Verifying document revisions before modifying them.
12. Detecting external filesystem changes.
13. Refreshing affected indexes.
14. Providing a programmatic interface.
15. Providing an initial MCP interface.

Initial versions may have more limited transaction, graph-query, extension or conflict-resolution capabilities than the anticipated mature system.

Such limitations should be explicit, particularly where they affect consistency or recovery guarantees.

More advanced capabilities should be introduced in response to demonstrated needs.

Wherzdat should begin using VaultDB as soon as the available functionality becomes sufficiently useful and reliable.

The resulting experience should guide further development.

## 35. Non-goals

VaultDB is not intended to become:

- A replacement for Obsidian.
- A proprietary document storage format.
- A general-purpose synchronization service.
- A complete revision-control system.
- A mandatory application schema framework.
- A comprehensive AI-agent orchestration platform.
- A replacement for every existing database engine.
- A high-throughput distributed transactional database.
- A document-level security framework for arbitrary application users.
- A universal file-format extraction engine.

VaultDB may integrate with tools that fulfil these responsibilities.

It should avoid absorbing responsibilities that can be better fulfilled by independent software operating over the same information substrate.

## 36. Architectural acceptance tests

Several conceptual acceptance tests should guide VaultDB's development.

### 36.1. Independence

A user should be able to shut down VaultDB and continue viewing, editing and organizing the vault using Obsidian or ordinary text editors.

No authoritative information should become inaccessible.

### 36.2. Reconstruction

Following a clean shutdown, a user should be able to delete VaultDB's derived databases and indexes.

On restarting VaultDB, those representations should be reconstructable from the vault.

### 36.3. Portability

A vault should be copyable to another computer using ordinary filesystem tools.

VaultDB should be able to index the copied vault without requiring restoration of a previous internal database.

### 36.4. Schema evolution

A user should be able to introduce a new frontmatter property without carrying out a conventional database schema migration.

VaultDB should discover the property and make it queryable.

### 36.5. External modification

A document modified through Obsidian or another external editor should eventually be reflected correctly in VaultDB's queries.

### 36.6. Conflict safety

An attempted VaultDB modification must not silently overwrite an incompatible external modification.

The operation should fail or resolve the changes through a well-defined compatible merge.

### 36.7. Transaction recovery

An interrupted VaultDB transaction should not be silently treated as successfully completed.

Available journal and revision information should support recovery or explicit conflict reporting.

### 36.8. Extensibility

An application should be able to introduce domain-specific property interpretation without changing the authoritative representation of existing documents.

### 36.9. Application independence

Wherzdat should be able to use VaultDB without requiring changes that make VaultDB unsuitable for unrelated applications.

### 36.10. Agent independence

An AI agent should be able to discover and query meaningful information without requiring the vault to have been created specifically for that agent or its underlying model.

## 37. Guiding architectural principles

The following principles summarize the intended character of VaultDB:

1. The filesystem is authoritative.
2. VaultDB does not own the information.
3. Obsidian compatibility does not imply an Obsidian dependency.
4. Document identity is based on vault-relative paths.
5. Content hashes describe revisions, not intrinsic identities.
6. Directory structure is part of the information model.
7. Tags and collections provide complementary classification mechanisms.
8. YAML frontmatter provides structured properties without mandatory schemas.
9. Property types are interpreted according to query context.
10. Markdown structure is meaningful and queryable.
11. Full-text search complements structured queries.
12. Attachments are independently queryable assets.
13. Markdown annotations enrich arbitrary files.
14. Relationships follow native document-linking conventions.
15. Internal databases and indexes are derived representations.
16. External editors are legitimate participants.
17. VaultDB employs optimistic concurrency.
18. Native file locking should be used where practical.
19. Incompatible modifications must not be silently overwritten.
20. VaultDB writes should be serialized where appropriate.
21. Transactional guarantees must reflect the capabilities of the operating environment.
22. Consistency and recoverability take precedence over write throughput.
23. External changes may be reflected asynchronously.
24. Extensions should remain inspectable and portable.
25. Executable extensions require explicit trust.
26. MCP is a first-class access mechanism.
27. Agentic instructions may themselves be ordinary documents.
28. Application-specific authorization belongs primarily above VaultDB.
29. Each VaultDB instance serves one vault.
30. VaultDB's operational files must be clearly identifiable and removable.
31. Revision history is independent infrastructure.
32. Development should be empirical and incremental.

## 38. Closing perspective

VaultDB should make it possible to build sophisticated software applications without trapping their information inside those applications.

Obsidian becomes a general-purpose human interface to the information.

VaultDB becomes a general-purpose database interface to the same information.

AI agents gain structured, textual and relational access without requiring a separate knowledge repository.

Specialized applications provide the workflows, business rules and user experiences appropriate to their respective domains.

Synchronization and revision-history tools remain independent.

All of these systems cooperate around an information substrate consisting of ordinary documents and files.

When introducing a new capability, we should ask whether its meaningful information can be represented naturally in the vault itself, rather than in a VaultDB-specific authoritative format.

The long-term success of VaultDB should not be measured solely by the sophistication of its query engine or the number of applications built on top of it.

It should also be measured by how little information is lost when VaultDB itself is removed.

**VaultDB supplies the machinery. The vault retains the information.**
