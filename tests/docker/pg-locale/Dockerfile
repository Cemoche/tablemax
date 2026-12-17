# Test-only PostgreSQL whose server messages are in French (see docker-compose.test.yml,
# service pg16fr). The Debian image ships the translated message catalogues (the .mo files of
# the postgresql packages), unlike postgres:16-alpine, and only needs the fr_FR.UTF-8 locale
# generated: `lc_messages = 'fr_FR.UTF-8'` is refused by the server without it.
FROM postgres:16-bookworm
RUN sed -i 's/^# *\(fr_FR.UTF-8 UTF-8\)/\1/' /etc/locale.gen \
 && locale-gen \
 && locale -a | grep -qi '^fr_FR.utf8$'
