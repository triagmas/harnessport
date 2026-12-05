# R2a: Windows ACL для token/state — design и threat model

**Статус: Proposed / BLOCKED для реализации в R2.** Текущее поведение сохранено:
Windows `CoreAuth` **fail-closed**, Core на Windows не запускается и не пишет
токен/БД. Это осознанное ограничение, не PASS.

## Модель угроз

1. Другой локальный пользователь читает `api-token` или `registry.sqlite`.
2. Наследование DACL от `%LOCALAPPDATA%`/`%TEMP%` даёт лишние права (Users,
   Everyone) на каталог состояния.
3. Reparse point (symlink/junction) подменяет каталог между проверкой и записью.
4. Гонка создания: файл создаётся с наследуемой DACL, затем «ужесточается» —
   окно чтения.
5. Антивирус/бэкап-агент с широкими правами — вне модели: он доверенный.

## Требуемая реализация (R2a follow-up)

- Создавать каталог и файл с **явной protected DACL**: только owner SID, без
  наследования; ACE: `FILE_ALL_ACCESS` для owner.
- Использовать Win32 API (`GetTokenInformation(TokenUser)`,
  `InitializeAcl`/`AddAccessAllowedAce`, `SetNamedSecurityInfoW` с
  `PROTECTED_DACL_SECURITY_INFORMATION`), а не `icacls`/shell.
- Открывать файл с `FILE_FLAG_OPEN_REPARSE_POINT` либо отклонять reparse point
  до записи; проверять, что родитель не переопределён.
- При любой ошибке API — отказ (fail-closed), без fallback на обычную запись.
- Проверять фактические права перечитыванием DACL и сверкой owner SID.
- Регрессии: (a) чужой SID не читает; (b) reparse point отклонён; (c) ошибка API
  даёт отказ и не создаёт файл; (d) успешный путь оставляет owner-only.

## Почему не в этом PR

Реализация требует нативной Windows-отладки Win32 ACL и отдельного security
review. В R2 сохранён fail-closed; это зафиксировано как blocker R2a, а не
скрытый PASS. После реализации обязательны native Windows tests (MSVC).
