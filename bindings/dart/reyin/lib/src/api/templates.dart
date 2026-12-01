// SPDX-License-Identifier: MIT OR Apache-2.0
// Template check, form and merge values used by the Reyin Dart binding.
import 'package:reyin_types/reyin_types.dart';

/// How serious a field problem is.
enum IssueSeverity { info, warning, error }

/// A problem with one QR payload field.
class FieldIssue {
  /// Creates an issue.
  const FieldIssue({
    required this.message,
    required this.field,
    this.severity = IssueSeverity.error,
  });

  /// Explanation shown to the user.
  final String message;

  /// Dotted path to the field, for example contact.emails.0.
  final String field;

  /// How serious the problem is.
  final IssueSeverity severity;
}

/// A problem found in a template document.
class TemplateIssue {
  /// Creates an issue.
  const TemplateIssue({
    required this.message,
    required this.field,
    this.severity = IssueSeverity.error,
  });

  /// How serious the problem is.
  final IssueSeverity severity;

  /// Explanation shown to the user.
  final String message;

  /// The document path the issue applies to.
  final String field;
}

/// A variable rendered as one form control.
class FormField {
  /// Creates a form field.
  const FormField({
    required this.label,
    required this.kind,
    required this.key,
    this.options = const [],
    this.required = false,
    this.defaultValue,
  });

  /// Choices for a choice variable; empty otherwise.
  final List<String> options;

  /// Text shown above the control.
  final String label;

  /// The declared variable kind.
  final VariableKind kind;

  /// The template variable key.
  final String key;

  /// Whether the user must provide a value.
  final bool required;

  /// A value prefilled from the template.
  final Object? defaultValue;

  /// Whether values must be treated as secrets and never persisted.
  bool get isSecret => switch (kind) {
        VariableKindSecret() => true,
        _ => false,
      };
}

/// The controls generated from a template.
class FormSchema {
  /// Creates a schema.
  const FormSchema({required this.fields});

  /// Fields in declaration order.
  final List<FormField> fields;
}

/// A CSV table (XLSX is temporarily disabled) used for record merging.
class ImportTable {
  /// Creates a table.
  const ImportTable({
    required this.rows,
    required this.headers,
    this.sheetNames = const [],
  });

  /// Data rows in file order.
  final List<List<String>> rows;

  /// Column headers.
  final List<String> headers;

  /// Worksheet names when the source is a spreadsheet.
  final List<String> sheetNames;
}

/// The result of merging records into a template.
class ResolveOutcome {
  /// Creates a merge result.
  const ResolveOutcome({
    required this.labels,
    this.containsSecrets = false,
    this.countersNext = const {},
    this.countersUsed = const {},
  });

  /// One resolved document per input record.
  final List<LabelDocument> labels;

  /// Whether a resolved label carries a secret.
  final bool containsSecrets;

  /// The next local counter values, keyed by variable.
  final Map<String, int> countersNext;

  /// Counter values consumed by this merge, keyed by variable.
  final Map<String, int> countersUsed;
}

/// A template shipped with the app.
class TemplateInfo {
  /// Creates a catalog entry.
  const TemplateInfo({
    required this.description,
    required this.name,
    required this.id,
    this.category = 'general',
  });

  /// The gallery group.
  final String category;

  /// A one-line summary.
  final String description;

  /// Display name.
  final String name;

  /// Stable template id, for example builtin:shipping-4x6.
  final String id;
}
