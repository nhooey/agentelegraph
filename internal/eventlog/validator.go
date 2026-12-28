package eventlog

import (
	"bytes"
	"fmt"
	"io/fs"
	"path"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/santhosh-tekuri/jsonschema/v6"

	"github.com/nhooey/agentelegraph"
)

// SchemaCatalog holds compiled Draft 2020-12 JSON Schemas for all 19 registered event types.
type SchemaCatalog struct {
	schemas map[EventType]*jsonschema.Schema
}

// LoadEmbeddedSchemaCatalog compiles every tracked schema under schemas/events/v1/*.schema.json
// from the embedded assets FS and verifies 1:1 coverage with AllEventSpecs().
func LoadEmbeddedSchemaCatalog() (*SchemaCatalog, error) {
	return LoadSchemaCatalogFromFS(agentelegraph.EventSchemasFS)
}

// LoadSchemaCatalogFromFS compiles all v1 event payload schemas from fsys.
func LoadSchemaCatalogFromFS(fsys fs.FS) (*SchemaCatalog, error) {
	entries, err := fs.ReadDir(fsys, SchemaDir)
	if err != nil {
		return nil, fmt.Errorf("read embedded schema dir %q: %w", SchemaDir, err)
	}
	foundFiles := make(map[string]struct{}, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".schema.json") {
			continue
		}
		foundFiles[entry.Name()] = struct{}{}
	}

	specs := AllEventSpecs()
	compiled := make(map[EventType]*jsonschema.Schema, len(specs))
	for _, spec := range specs {
		if _, ok := foundFiles[spec.SchemaFile]; !ok {
			return nil, fmt.Errorf("missing embedded schema file %q for event %q", spec.SchemaFile, spec.ShortName)
		}
		delete(foundFiles, spec.SchemaFile)

		raw, err := fs.ReadFile(fsys, path.Join(SchemaDir, spec.SchemaFile))
		if err != nil {
			return nil, fmt.Errorf("read schema %q: %w", spec.SchemaFile, err)
		}
		doc, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
		if err != nil {
			return nil, fmt.Errorf("parse schema %q: %w", spec.SchemaFile, err)
		}
		compiler := jsonschema.NewCompiler()
		if err := compiler.AddResource(spec.DataSchemaURI, doc); err != nil {
			return nil, fmt.Errorf("register schema resource %q: %w", spec.DataSchemaURI, err)
		}
		schema, err := compiler.Compile(spec.DataSchemaURI)
		if err != nil {
			return nil, fmt.Errorf("compile Draft 2020-12 schema %q: %w", spec.SchemaFile, err)
		}
		compiled[spec.ShortName] = schema
	}

	if len(foundFiles) > 0 {
		orphans := make([]string, 0, len(foundFiles))
		for name := range foundFiles {
			orphans = append(orphans, name)
		}
		return nil, fmt.Errorf("unregistered schema files found under %q: %v", SchemaDir, orphans)
	}

	return &SchemaCatalog{schemas: compiled}, nil
}

// ValidateData validates a raw JSON payload against the compiled Draft 2020-12 schema for eventType.
func (c *SchemaCatalog) ValidateData(eventType EventType, rawData []byte) error {
	schema, ok := c.schemas[eventType]
	if !ok {
		return fmt.Errorf("no compiled schema for event type %q", eventType)
	}
	inst, err := jsonschema.UnmarshalJSON(bytes.NewReader(rawData))
	if err != nil {
		return fmt.Errorf("decode JSON payload for %q: %w", eventType, err)
	}
	if err := schema.Validate(inst); err != nil {
		return fmt.Errorf("payload for %q failed schema validation: %w", eventType, err)
	}
	return nil
}

// ValidateEnvelope checks CloudEvents 1.0 envelope invariants and validates env.Data
// against the pinned Draft 2020-12 payload schema.
func (c *SchemaCatalog) ValidateEnvelope(env Envelope) error {
	if env.SpecVersion != SpecVersion {
		return fmt.Errorf("invalid specversion %q: want %q", env.SpecVersion, SpecVersion)
	}
	parsedID, err := uuid.Parse(env.ID)
	if err != nil {
		return fmt.Errorf("invalid UUID id %q: %w", env.ID, err)
	}
	if parsedID.Version() != 7 {
		return fmt.Errorf("envelope id %q has UUID version %d: want 7", env.ID, parsedID.Version())
	}
	if parsedID.Variant() != uuid.RFC4122 {
		return fmt.Errorf("envelope id %q has UUID variant %v: want RFC4122", env.ID, parsedID.Variant())
	}
	if !strings.HasSuffix(env.Time, "Z") {
		return fmt.Errorf("envelope time %q must be UTC with trailing Z", env.Time)
	}
	if _, err := time.Parse(time.RFC3339Nano, env.Time); err != nil {
		return fmt.Errorf("invalid RFC 3339 nanosecond time %q: %w", env.Time, err)
	}
	if !strings.HasPrefix(env.Source, SourcePrefix) || len(env.Source) <= len(SourcePrefix) {
		return fmt.Errorf("invalid source URN %q: must start with %q and include node identifier", env.Source, SourcePrefix)
	}
	spec, ok := LookupSpecByCloudEventsType(env.Type)
	if !ok {
		return fmt.Errorf("unregistered CloudEvents type %q", env.Type)
	}
	if strings.TrimSpace(env.Subject) == "" {
		return fmt.Errorf("envelope subject must be non-empty")
	}
	if env.DataContentType != DataContentTypeJSON {
		return fmt.Errorf("invalid datacontenttype %q: want %q", env.DataContentType, DataContentTypeJSON)
	}
	if env.DataSchema != spec.DataSchemaURI {
		return fmt.Errorf("mismatched dataschema %q: want %q", env.DataSchema, spec.DataSchemaURI)
	}
	return c.ValidateData(spec.ShortName, env.Data)
}
