import { describe, expect, it } from 'vitest';
import { clearHashFromLocation, extractTicketFromHash, extractTicketFromUserInput } from './pairing';

describe('pairing ticket extraction & fragment hygiene', () => {
  const ticket = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';

  it('extracts ticket from direct #t= fragment', () => {
    expect(extractTicketFromHash(`#t=${ticket}`)).toBe(ticket);
  });

  it('extracts ticket from route fragment with query', () => {
    expect(extractTicketFromHash(`#/timeline?t=${ticket}`)).toBe(ticket);
  });

  it('returns null for empty or missing or short tickets', () => {
    expect(extractTicketFromHash('')).toBeNull();
    expect(extractTicketFromHash('#/search')).toBeNull();
    expect(extractTicketFromHash('#t=short')).toBeNull();
  });

  it('extracts ticket from user pasted full URL', () => {
    expect(extractTicketFromUserInput(`  http://127.0.0.1:8766/#t=${ticket}  `)).toBe(ticket);
  });

  it('extracts from bare ticket or hash substring, rejects garbage', () => {
    expect(extractTicketFromUserInput(ticket)).toBe(ticket);
    expect(extractTicketFromUserInput(`http://localhost:8766/#t=${ticket}`)).toBe(ticket);
    expect(extractTicketFromUserInput('hello world')).toBeNull();
    expect(extractTicketFromUserInput('')).toBeNull();
  });

  it('clearHashFromLocation strips fragment while keeping path and query', () => {
    expect(clearHashFromLocation({ pathname: '/', search: '?x=1' })).toBe('/?x=1');
    expect(clearHashFromLocation({ pathname: '/index.html', search: '' })).toBe('/index.html');
  });
});
