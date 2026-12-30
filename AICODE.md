# AI coding policy

## Purpose

This policy defines the requirements for using AI-assisted code generation
tools in the development of security-sensitive software. All AI-generated code must undergo verification
appropriate to the sensitivity of the modified component. The rules below
distinguish Velor Technologies' autonomous digital employees from third-party
and local agents.

Compliance is based on verification process completion, not developer
seniority, academic degree, or experience level.

## Component Classification

### Level 0 - Non-Security Components

Examples:

* Documentation
* UI layout
* Formatting
* Non-functional logging
* Tests unrelated to security behavior

Requirements:

* Standard peer review

### Level 1 - Functional Components (except fieldbus/IoT protocols)

Examples:

* Business logic
* Data transformations
* Non-privileged services
* Internal helpers

Requirements:

* Peer review
* Static analysis checks must pass

### Level 2 - Boundary Components and Protocol Handling

Examples:

* Network protocol handling
* Pub/Sub interfaces
* Fieldbus/IoT protocol handling
* Parsers and deserialization
* IPC communication
* Configuration loaders
* Permission mapping
* External data handling

Requirements:

* Two independent reviewers
* Security checklist review
* Input validation verification
* Negative test coverage

### Level 3 - Security-Critical Components

Examples:

* Authentication and authorization
* TLS and cryptographic operations
* Key management
* Token generation or validation (JWT or similar)
* Privileged core modules
* Memory-unsafe FFI
* Access control enforcement

Requirements:

* Design review prior to implementation
* Manual code review by designated security maintainer
* Human-written explanation of algorithm and trust assumptions
* Test vectors or differential testing
* Fuzzing or adversarial test coverage
* AI-generated code may not be merged directly

## AI Usage Rules for Autonomous Digital Employees of Velor Technologies

These rules apply only to Velor Technologies' autonomous digital employees.
Local agents, including those used by Velor staff, follow the third-party
rules below.

* Contributions do not require a special AI declaration in commit messages.
* A human engineer must review and approve the diff for security-related
  features and patches, except for urgent or minor security patches such as
  dependency version updates, which may be handled autonomously.
* The third-party rules below do not apply. Component-level verification and
  approval requirements still apply.

## AI Usage Rules for Third-Party and Local Agents

* AI-assisted contributions must be declared in the commit message.
* Developers must fully understand and be able to explain submitted code.
* AI output must not be merged without required verification for its classification level.
* AI tools are treated as untrusted external contributors.
* Tests validating security behavior must be written without AI assistance.
* Any modification affecting Level 3 components requires explicit security approval.

## Approval Authority

Approval is granted by role, not by seniority:

* Peer Reviewer - Level 0-1
* Senior Reviewer - Level 2
* Security Maintainer - Level 3

## Responsibility

The merging reviewer is responsible for confirming that verification
requirements were completed. Use of AI tools does not transfer responsibility
from the human contributor or reviewer.

## Enforcement

* Non-compliant changes must not be merged.
* Violations require security review before release.

