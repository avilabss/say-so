"""Sets GlitchTip up for Say So, once: docker compose exec -T glitchtip ./manage.py shell < glitchtip.py

One project for all apps, with the key from .env. Everything here can also be clicked together in GlitchTip.
"""
import os
import uuid

from apps.organizations_ext.models import Organization
from apps.projects.models import Project, ProjectKey
from apps.teams.models import Team
from apps.users.models import User

users = User.objects.filter(is_superuser=True)
assert users, "Create the first user before this: README.md, step 5"
organization, _ = Organization.objects.get_or_create(slug="say-so", defaults={"name": "Say So"})
project, _ = Project.objects.get_or_create(slug="reports", organization=organization, defaults={"name": "Reports"})
assert project.pk == 1, f"compose.yml expects project 1, but this is {project.pk}"
team, _ = Team.objects.get_or_create(slug="say-so", organization=organization)
team.projects.add(project)
for user in users:
    if not organization.users.filter(pk=user.pk).exists():
        organization.add_user(user)
    team.members.add(organization.organization_users.get(user=user))
key = uuid.UUID(os.environ["GLITCHTIP_KEY"])
if not ProjectKey.objects.filter(project=project, public_key=key).exists():
    ProjectKey.objects.filter(project=project).delete()
    ProjectKey.objects.create(project=project, public_key=key)
print("GlitchTip is ready for reports")
