// Package agentelegraph embeds shared tracked repository assets used by the Go
// broker without duplicating tracked configuration, schema, migration, or skill files.
package agentelegraph

import "embed"

// DefaultsYAML holds the shipped shared configuration defaults from config/defaults.yaml.
//
//go:embed config/defaults.yaml
var DefaultsYAML []byte

// SchemaYAML holds the shipped Draft 2020-12 JSON Schema from config/schema.yaml.
//
//go:embed config/schema.yaml
var SchemaYAML []byte

// GoExtensionsYAML holds Go-only coexistence configuration defaults from config/go-extensions.yaml.
//
//go:embed config/go-extensions.yaml
var GoExtensionsYAML []byte

// GoExtensionsSchemaYAML holds Go-only coexistence Draft 2020-12 schema extensions from config/go-extensions.schema.yaml.
//
//go:embed config/go-extensions.schema.yaml
var GoExtensionsSchemaYAML []byte

// MigrationsFS embeds the SQLite schema migrations under migrations/*.sql verbatim.
//
//go:embed migrations/*.sql
var MigrationsFS embed.FS

// EventSchemasFS embeds the Draft 2020-12 CloudEvents payload schemas under schemas/events/v1/*.schema.json.
//
//go:embed schemas/events/v1/*.schema.json
var EventSchemasFS embed.FS

// SkillMD holds the canonical shared skill guide from skills/agentelegraph/SKILL.md.
//
//go:embed skills/agentelegraph/SKILL.md
var SkillMD []byte
