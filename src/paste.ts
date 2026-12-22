// Preserve printable text, tabs and line breaks; remove terminal control sequences.
export const plainText = (text: string) => text.replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '');
